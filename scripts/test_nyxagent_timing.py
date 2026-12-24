"""Offline regression cases for the LT-08 timing probe. No credentials or network."""
import importlib.util
import io
import json
from pathlib import Path
import unittest
from unittest.mock import MagicMock, patch
import uuid

spec = importlib.util.spec_from_file_location("probe", Path(__file__).with_name("test-nyxagent-timing-live.py"))
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)

TURN = str(uuid.uuid4())
CHAT = "nyxa-" + uuid.uuid4().hex


def frames():
    return [
        (50, dict(event="turn.status", turn_id=TURN, conversation_id=CHAT)),
        (52, dict(event="turn.notice", code="context_reset")),
        (60, dict(event="block.started")),
        (80, dict(event="turn.status", turn_id=TURN, conversation_id=CHAT, engine_accepted=True)),
        (100, dict(event="block.delta", text=" ")),
        (3250, dict(event="block.delta", text="4")),
        (3300, dict(event="block.delta", text="2")),
        (3310, dict(event="block.completed", block={"text": " 42"})),
        (3400, dict(event="turn.completed", status="completed", turn_id=TURN,
                    turn_metadata=dict(attempts=2, capacity_wait_ms=0, timing=dict(
                        first_output_ms=600, model_calls=1, secret="canary")))),
    ]


def stream(rows):
    body = io.BytesIO()
    for index, (_, event) in enumerate(rows, start=1):
        data = json.dumps({"cursor": index, **event})
        body.write(f": keepalive\r\n\r\nevent: {event['event']}\r\ndata: {data}\r\n\r\n".encode())
    body.seek(0)
    return probe.events(body, iter(ms for ms, _ in rows).__next__)


class TimingTests(unittest.TestCase):
    def setUp(self):
        self.sample = {"events": 0, "notices": 0}

    def test_first_nonblank_delta_is_independent_of_semantic_output(self):
        self.assertEqual(probe.observe(stream(frames()), self.sample, None), " 42")
        self.assertEqual(self.sample["first_event_ms"], 50)
        self.assertEqual(self.sample["first_text_ms"], 3250)
        self.assertEqual(self.sample["event_to_text_ms"], 3200)
        self.assertEqual(self.sample["text_to_terminal_ms"], 150)
        self.assertEqual(self.sample["engine_accepted_ms"], 80)
        self.assertEqual(self.sample["accepted_to_text_ms"], 3170)
        self.assertEqual(self.sample["server"]["first_output_ms"], 600)
        self.assertEqual(self.sample["server"]["capacity_wait_ms"], 0)
        self.assertEqual(self.sample["notices"], 1)
        self.assertNotIn("canary", json.dumps(self.sample))

    def test_missing_server_metrics_are_not_zero(self):
        rows = frames()
        rows[-1][1]["turn_metadata"] = None
        probe.observe(stream(rows), self.sample, CHAT)
        self.assertIsNone(self.sample["server"]["first_output_ms"])
        self.assertIsNone(self.sample["server"]["capacity_wait_ms"])

    def test_reject_lost_corrupt_or_wrong_turn(self):
        for i, change in [(2, dict(cursor=2)), (1, dict(cursor=5)),
                          (0, dict(conversation_id="nyxa-" + uuid.uuid4().hex)),
                          (-1, dict(turn_id=str(uuid.uuid4()))), (-1, dict(status="failed")),
                          (-2, dict(block={"text": "0"})), (5, dict(text="0"))]:
            with self.subTest(change=change), self.assertRaises(probe.ProbeError):
                rows = frames()
                rows[i][1].update(change)
                probe.observe(stream(rows), dict(events=0, notices=0), CHAT)

    def test_require_a_delta_and_exactly_one_terminal(self):
        rows = frames()
        for broken in [rows[:-1], rows + rows[-1:], rows[:5] + rows[-2:]]:
            with self.assertRaises(probe.ProbeError):
                probe.observe(stream(broken), dict(events=0, notices=0), None)

    def test_truncation_does_not_count_as_a_frame(self):
        with self.assertRaises(probe.ProbeError):
            list(probe.events(io.BytesIO(b'event: turn.status\ndata: {}\n'), lambda: 0))

    def test_threshold_uses_text_and_history_is_checked_after_slow_text(self):
        for target, saved, code in [(3250, " 42", 0), (3249, " 42", 1), (3249, "wrong", 2)]:
            conn = MagicMock()
            sse, history = MagicMock(status=200), MagicMock(status=200)
            sse.headers.get_content_type.return_value = "text/event-stream"
            sse.__enter__.return_value = sse
            history.__enter__.return_value = history
            conn.getresponse.side_effect = [sse, history]

            def read_history(limit):
                prompt = json.loads(conn.request.call_args_list[0].args[2])["text"]
                return json.dumps(dict(conversation=dict(id=CHAT), messages=[
                    dict(role=role, text=text, turn_id=TURN, status="completed")
                    for role, text in [("user", prompt), ("assistant", saved)]]))

            history.read.side_effect = read_history
            argv = ["probe", "--origin", "https://example.test", "--target-ms", str(target)]
            with self.subTest(target=target, saved=saved), patch.object(probe, "connection", return_value=conn), \
                    patch.object(probe, "events", return_value=stream(frames())), \
                    patch.dict(probe.os.environ, NYXID_LIVE_TOKEN="canary"), \
                    patch.object(probe.sys, "argv", argv), \
                    patch.object(probe.sys, "stdout", new_callable=io.StringIO) as output:
                self.assertEqual(probe.main(), code)
                self.assertEqual([call.args[0] for call in conn.request.call_args_list], ["POST", "GET"])
                self.assertNotIn("QA-", output.getvalue())
                self.assertNotIn("canary", output.getvalue())

    def test_failure_never_reposts_or_prints_private_data(self):
        with patch.object(probe, "connection") as connect, patch.dict(probe.os.environ, NYXID_LIVE_TOKEN="canary"), \
                patch.object(probe.sys, "argv", ["probe", "--origin", "https://example.test"]), \
                patch.object(probe.sys, "stdout", new_callable=io.StringIO) as output:
            conn = connect.return_value
            conn.getresponse.side_effect = OSError("canary")
            self.assertEqual(probe.main(), 2)
            self.assertEqual(conn.request.call_count, 1)
            self.assertNotIn("canary", output.getvalue())

    def test_no_bearer_over_remote_http_or_url_credentials(self):
        for origin in ["http://example.test", "https://name@example.test", "https://example.test/path"]:
            with self.assertRaises(probe.ProbeError):
                probe.connection(origin)


if __name__ == "__main__":
    unittest.main()
