#!/usr/bin/env python3
"""Measure one LT-08 arithmetic turn. This writes history and may incur charges."""
import argparse
from contextlib import closing
from datetime import datetime, timezone
import http.client
import json
import os
import re
import sys
import time
from urllib.parse import urlsplit
import uuid

API = "/api/v1/assistant/nyxagent"
MAX_BYTES = 2 * 1024 * 1024


class ProbeError(Exception):
    """Only fixed, content-free diagnostics may reach the console."""


def require(condition, message):
    if not condition:
        raise ProbeError(message)


def conversation_id(value):
    if not re.fullmatch(r"nyxa-[0-9a-f]{32}", value):
        raise ValueError("Expected a NyxAgent conversation ID")
    return value


def connection(origin):
    url = urlsplit(origin)
    require(url.hostname and "@" not in url.netloc and url.path in ("", "/")
            and not url.query and not url.fragment, "Expected an API origin")
    if url.scheme == "https":
        return http.client.HTTPSConnection(url.hostname, url.port, timeout=60)
    require(url.scheme == "http" and url.hostname in ("127.0.0.1", "::1", "localhost"),
            "Use HTTPS outside loopback")
    return http.client.HTTPConnection(url.hostname, url.port, timeout=60)


def events(response, elapsed):
    # Timestamp a complete SSE frame before JSON parsing. Keepalives are comments.
    remaining = MAX_BYTES
    data = []
    name = None
    while True:
        raw = response.readline(remaining + 1)
        if not raw:
            require(not data and name is None, "Truncated SSE frame")
            return
        remaining -= len(raw)
        require(remaining >= 0, "Unexpectedly large arithmetic stream")
        line = raw.rstrip(b"\r\n")
        if not line:
            if data:
                received = elapsed()
                event = json.loads(b"\n".join(data))
                require(isinstance(event, dict) and name and event.get("event") == name,
                        "Mismatched SSE event")
                yield received, event
            data, name = [], None
        elif line.startswith(b"data:"):
            data.append(line[5:].lstrip(b" "))
        elif line.startswith(b"event:"):
            name = line[6:].strip().decode("utf-8")


def number(source, key):
    value = source.get(key)
    return value if type(value) is int and value >= 0 else None


def observe(frames, sample, conversation):
    terminal = None
    answer = None
    deltas = []
    for ms, event in frames:
        require(terminal is None, "Event after terminal")
        sample["events"] += 1
        require(number(event, "cursor") == sample["events"], "SSE cursor gap or duplicate")
        sample.setdefault("first_event_ms", ms)
        kind = event["event"]
        if kind == "turn.status":
            turn = str(uuid.UUID(event["turn_id"]))
            current = conversation_id(event["conversation_id"])
            require(conversation in (None, current) and sample.get("turn_id", turn) == turn,
                    "Turn or conversation changed")
            conversation = current
            sample.update(conversation_id=current, turn_id=turn)
            if event.get("engine_accepted") is True:
                sample.setdefault("engine_accepted_ms", ms)
        elif kind == "turn.notice":
            sample["notices"] += 1
        elif kind == "block.delta":
            text = event["text"]
            require(isinstance(text, str), "Invalid delta")
            deltas.append(text)
            if text.strip() and "first_text_ms" not in sample:
                sample["first_text_ms"] = ms
                sample["event_to_text_ms"] = ms - sample["first_event_ms"]
                if "engine_accepted_ms" in sample:
                    sample["accepted_to_text_ms"] = ms - sample["engine_accepted_ms"]
        elif kind == "block.completed":
            answer = event["block"]["text"]
        elif kind == "turn.completed":
            terminal = event
            sample["terminal_ms"] = ms
            require("conversation_id" in sample and event["turn_id"] == sample["turn_id"],
                    "Terminal turn mismatch")
            metadata = event.get("turn_metadata") or {}
            timing = metadata.get("timing") or {}
            sample["server"] = {key: number(metadata, key) for key in ("attempts", "capacity_wait_ms")}
            sample["server"].update({key: number(timing, key) for key in (
                "queue_wait_ms", "admission_wait_ms", "first_output_ms", "model_ms",
                "model_calls", "tool_ms", "tool_calls", "total_ms")})
    require(terminal is not None, "Missing terminal")
    require(terminal.get("status") == "completed" and not terminal.get("error"), "Turn failed or cancelled")
    require("first_text_ms" in sample, "Missing nonblank text delta")
    require("".join(deltas) == answer and answer.strip() == "42", "Incorrect or inconsistent answer")
    sample["text_to_terminal_ms"] = sample["terminal_ms"] - sample["first_text_ms"]
    return answer


def run(conn, token, conversation, sample):
    prompt = f"QA-{uuid.uuid4()} What is 17 + 25? Reply with only the number."
    payload = {"text": prompt}
    if conversation:
        payload["conversation_id"] = conversation
    headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json",
               "Accept": "text/event-stream"}
    body = json.dumps(payload)
    sample["started_utc"] = datetime.now(timezone.utc).isoformat()
    start = time.monotonic_ns()

    def elapsed():
        return (time.monotonic_ns() - start) // 1_000_000

    conn.request("POST", API + "/turns", body, headers)
    with conn.getresponse() as response:
        sample.update(headers_ms=elapsed(), http_status=response.status)
        require(response.status == 200, "Turn request rejected")
        require(response.headers.get_content_type() == "text/event-stream", "Expected SSE")
        if "x-nyxid-turn-id" in response.headers:
            sample["turn_id"] = str(uuid.UUID(response.headers["x-nyxid-turn-id"]))
        answer = observe(events(response, elapsed), sample, conversation)

    # Read-only verification, outside the timed region. Never repeat the POST.
    headers["Accept"] = "application/json"
    conn.request("GET", API + "/conversations/" + sample["conversation_id"] + "?limit=2", headers=headers)
    with conn.getresponse() as response:
        require(response.status == 200, "History unavailable")
        raw = response.read(MAX_BYTES + 1)
        require(len(raw) <= MAX_BYTES, "Unexpectedly large history")
        history = json.loads(raw)
    require(history["conversation"]["id"] == sample["conversation_id"], "Wrong history")
    pair = [(row["role"], row["text"]) for row in history["messages"]
            if row["turn_id"] == sample["turn_id"] and row["status"] == "completed"]
    require(pair == [("user", prompt), ("assistant", answer)], "History mismatch")
    sample["history_matched"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--origin", required=True, help="NyxID API origin, no path")
    parser.add_argument("--conversation", type=conversation_id, help="Dedicated QA conversation ID")
    parser.add_argument("--target-ms", type=int, default=3000, help="First text diagnostic boundary")
    args = parser.parse_args()
    token = os.environ.get("NYXID_LIVE_TOKEN")
    if not token or args.target_ms <= 0:
        parser.error("Set NYXID_LIVE_TOKEN and use a positive target")
    sample = {"events": 0, "notices": 0, "target_ms": args.target_ms}
    try:
        with closing(connection(args.origin)) as conn:
            run(conn, token, args.conversation, sample)
        sample["outcome"] = "ok" if sample["first_text_ms"] <= args.target_ms else "slow"
    except ProbeError as exc:
        sample.update(outcome="invalid", reason=str(exc))
    except (OSError, http.client.HTTPException, ValueError, KeyError, TypeError, AttributeError, RecursionError):
        sample.update(outcome="invalid", reason="Transport or protocol failure")
    print(json.dumps(sample, sort_keys=True))
    return {"ok": 0, "slow": 1, "invalid": 2}[sample["outcome"]]


if __name__ == "__main__":
    sys.exit(main())
