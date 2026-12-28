"""Regression tests for the offline, metadata-only turn trace reader."""
import importlib.util
import io
import json
from pathlib import Path
import unittest
from unittest.mock import patch
import uuid

spec = importlib.util.spec_from_file_location("turn_trace", Path(__file__).with_name("turn-trace.py"))
trace = importlib.util.module_from_spec(spec)
spec.loader.exec_module(trace)
TURN = str(uuid.uuid4())
INSTANCE = str(uuid.uuid4())
REQUEST = str(uuid.uuid4())


def record(**changes):
    value = dict(schema_version=1, target=trace.TARGET, service="nyxid", instance_id=INSTANCE,
                 timestamp="2026-11-07T01:00:00Z", turn_id=TURN, trace_id=TURN.replace("-", ""),
                 span_id="0000000000000001", request_id=REQUEST, stage="engine", phase="start")
    value.update(changes)
    return value


def read(values):
    return trace.read_records([io.BytesIO(b"\n".join(json.dumps(v).encode() for v in values))], TURN)


class ReaderTests(unittest.TestCase):
    def test_first_text_calls_are_per_turn_and_per_producer(self):
        def at(second, stage, phase="milestone", number=1, **extra):
            return record(stage=stage, phase=phase, timestamp=f"2026-11-07T01:00:{second:02}Z",
                          span_id=f"{number:016x}", **extra)

        peer = str(uuid.uuid4())
        other = str(uuid.uuid4())
        rows = [
            at(0, "admission", "start", process_ms=100),
            at(1, "proxy", "start", 2), at(1, "model", number=2),
            at(1, "model", "start", 9, service="nyxagent", instance_id=peer),
            at(2, "model", "end", 9, service="nyxagent", instance_id=peer, outcome="completed"),
            at(2, "proxy", "end", 2, outcome="completed"),
            at(2, "mcp", "start", 3),
            at(3, "mcp", "end", 3, outcome="failed", tool_family="service_execution",
               tool_outcome="failed", failure_kind="connection_unavailable", arguments="secret-canary"),
            at(4, "mcp", "start", 4),
            at(5, "acknowledgement_created", number=4, process_ms=5100),
            at(6, "mcp", "end", 4, outcome="rejected", tool_family="workspace", tool_outcome="waiting"),
            at(6, "mcp", "start", 5),
            at(6, "acknowledgement_reused", number=5, process_ms=6100),
            at(7, "mcp", "end", 5, outcome="rejected", tool_outcome="rejected", failure_kind="denied"),
            at(7, "proxy", "start", 6, instance_id=peer), at(7, "model", number=6, instance_id=peer),
            at(8, "first_text", process_ms=8100, duration_ms=8200),
            at(9, "proxy", "end", 6, instance_id=peer, outcome="completed"),
            at(9, "mcp", "start", 7), at(10, "mcp", "end", 7, outcome="completed", tool_outcome="success"),
            at(11, "execution", outcome="completed"),
            at(2, "mcp", "start", 8, turn_id=other, trace_id=other.replace("-", "")),
            at(2, "first_text", turn_id=other, trace_id=other.replace("-", "")),
            # Unrelated proxy with the same local span ID on another replica.
            at(1, "proxy", "start", 6), at(2, "proxy", "end", 6, outcome="completed"),
        ]
        events, invalid, _ = read(list(reversed(rows)) + rows)
        self.assertEqual(invalid, 0)
        result = trace.report(TURN, events)
        summary = result["iterations"]
        self.assertEqual(summary["admission_to_card_ms"], 5000)
        self.assertEqual(summary["card_to_first_text_ms"], 3000)
        self.assertEqual(summary["post_to_first_text_ms"], 8200)
        self.assertEqual(summary["calls"]["nyxid_tool"],
                         {"observed": 4, "started_before_text": 3, "ended_before_text": 3})
        self.assertEqual(summary["calls"]["nyxid_model"],
                         {"observed": 2, "started_before_text": 2, "ended_before_text": 1})
        self.assertEqual(summary["calls"]["nyxagent_model"]["observed"], 1)
        self.assertEqual([s["tool_call_index"] for s in result["steps"] if s["stage"] == "mcp"], [1, 2, 3, 4])
        self.assertNotIn("secret-canary", json.dumps(result))
        self.assertIn("service_execution failed connection_unavailable", trace.render_text(result))

    def test_no_tools_replay_and_missing_milestones(self):
        admission = record(stage="admission", process_ms=30)
        replay = record(stage="replay", phase="end", outcome="streamed", span_id="0000000000000002")
        ended = record(stage="execution", phase="milestone", outcome="cancelled")
        for rows in [[admission, replay, ended], [admission, ended]]:
            summary = trace.report(TURN, read(rows)[0])["iterations"]
            self.assertIsNone(summary["first_text"])
            self.assertIsNone(summary["admission_to_card_ms"])
            self.assertIsNone(summary["calls"]["nyxid_tool"]["started_before_text"])
            self.assertIsNone(summary["calls"]["nyxagent_model"]["observed"])
        text = record(stage="first_text", phase="milestone", process_ms=55)
        card = record(stage="acknowledgement_created", phase="milestone", process_ms=45,
                      instance_id=str(uuid.uuid4()))
        summary = trace.report(TURN, read([admission, card, text, ended])[0])["iterations"]
        self.assertEqual(summary["calls"]["nyxid_tool"]["observed"], 0)
        self.assertIsNone(summary["admission_to_card_ms"])
        self.assertIsNone(summary["card_to_first_text_ms"])

    def test_tool_metadata_is_closed(self):
        for field in trace.TOOL_FIELDS:
            for invalid in [[], True, "secret-canary"]:
                self.assertIsNone(trace.clean_record(record(stage="mcp", phase="end", **{field: invalid})))
        self.assertIsNone(trace.clean_record(record(stage="first_text", phase="start")))
        self.assertIsNone(trace.clean_record(record(stage="first_text", phase="milestone", process_ms=-1)))

    def test_identifiers(self):
        self.assertEqual(trace.identifier(TURN.replace("-", "").upper()), TURN)
        for value in ["needle", str(uuid.uuid1()), None, [], {}]:
            self.assertIsNone(trace.identifier(value))

    def test_malformed_fields_never_echo_or_crash(self):
        for field in ["service", "stage", "phase", "outcome", "timestamp", "span_id", "turn_id", "request_id"]:
            for value in [[], {}, "secret-canary", True]:
                self.assertIsNone(trace.clean_record(record(**{field: value})), (field, value))
        for field in ["duration_ms", "http_status", "error_code"]:
            self.assertIsNone(trace.clean_record(record(**{field: True})))

    def test_unknown_fields_are_discarded(self):
        rows, invalid, _ = read([record(body="secret-canary", headers={"Authorization": "secret-canary"}), record(phase="end", outcome="failed", duration_ms=10)])
        result = trace.report(TURN, rows, invalid)
        self.assertNotIn("secret-canary", json.dumps(result))
        self.assertNotIn("secret-canary", trace.render_text(result))
        self.assertEqual(result["coverage"]["services_missing"], ["nyxagent"])

    def test_out_of_order_duplicates_and_instance_recovery(self):
        start = record(stage="admission")
        end = record(stage="execution", phase="milestone", outcome="completed", duration_ms=100, instance_id=str(uuid.uuid4()))
        rows, invalid, truncated = read([end, start, start])
        result = trace.report(TURN, rows, invalid, truncated)
        self.assertEqual(len(rows), 2)
        self.assertEqual(result["execution"]["duration_ms"], 100)
        self.assertFalse(result["execution"]["incomplete"])
        self.assertEqual(len(result["execution"]["instances"]), 2)

    def test_queued_ingress_can_precede_or_follow_link(self):
        ingress = record(stage="ingress", turn_id=None, trace_id=None, span_id="0000000000000009")
        link = record(stage="admission", phase="link", ingress_request_id=REQUEST)
        for values in [[ingress, link], [link, ingress]]:
            rows, _, _ = read(values)
            result = trace.report(TURN, rows)
            self.assertEqual(len(rows), 2)
            self.assertEqual(result["coverage"]["ingress_requests_missing"], [])
        result = trace.report(TURN, [trace.clean_record(link)])
        self.assertEqual(result["coverage"]["ingress_requests_missing"], [REQUEST])

    def test_guest_service_failure_preserves_only_exact_turn_evidence(self):
        failed = record(stage="mcp", phase="milestone", outcome="failed",
                        guest_service_failure="downstream_http_error", http_status=500)
        gap = record(stage="ingress", phase="milestone", turn_id=None, trace_id=None,
                     gap_reason="missing_parent")
        unlinked = dict(gap, outcome="rejected", guest_service_failure="approval_required")
        link = record(stage="admission", phase="link", ingress_request_id=REQUEST)
        invalid = [dict(failed, guest_service_failure="secret-canary"),
                   dict(failed, outcome="rejected"), dict(failed, http_status=None),
                   dict(failed, gap_reason="missing_parent"),
                   dict(unlinked, gap_reason=None), dict(unlinked, outcome="failed")]
        rows, invalid_count, _ = read([gap, unlinked, link, failed, *invalid])
        result = trace.report(TURN, rows, invalid_count)
        self.assertEqual(invalid_count, len(invalid))
        self.assertEqual(result["coverage"]["ingress_requests_missing"], [])
        rendered = trace.render_text(result)
        self.assertIn("nyxid/mcp milestone: failed, downstream_http_error (HTTP 500)", rendered)
        self.assertNotIn("approval_required", json.dumps(result))
        self.assertNotIn("secret-canary", json.dumps(result))

    def test_rfc3339_fractional_timestamps_preserve_monotonic_duration(self):
        cases = [
            ("2026-11-19T21:51:23.509329997Z", "2026-11-19T21:51:23.509329+00:00"),
            ("2026-11-20T05:51:23.509329997+08:00", "2026-11-19T21:51:23.509329+00:00"),
        ]
        for digits in ["1", "12", "123", "1234", "12345", "123456", "1234567", "12345678"]:
            for zone in ["Z", "+08:00"]:
                hour = "21" if zone == "Z" else "13"
                cases.append((f"2026-11-19T21:51:23.{digits}{zone}",
                              f"2026-11-19T{hour}:51:23.{digits[:6].ljust(6, '0')}+00:00"))
        for timestamp, expected in cases:
            with self.subTest(timestamp=timestamp):
                cleaned = trace.clean_record(record(timestamp=timestamp, duration_ms=4321))
                self.assertEqual(cleaned["timestamp"], expected)
                self.assertEqual(cleaned["duration_ms"], 4321)

    def test_invalid_fractional_and_non_string_timestamps_are_rejected(self):
        invalid = [None, 42, True, [], {},
                   "2026-11-19T21:51:23.1234567890Z",
                   "2026-11-19T21:51:23.1234567890+08:00",
                   "2026-11-19T21:51:23.Z", "2026-11-19T21:51:23.xZ",
                   "2026-11-19T21:51:23.12.3Z", "2026-11-19T21:51:23,123Z",
                   "2026-11-19T21:51:23.123", "2026-11-19T21:51:23.123+08:00.1",
                   "2026-11-19T21:51:23.123Z\n"]
        for timestamp in invalid:
            with self.subTest(timestamp=timestamp):
                self.assertIsNone(trace.clean_record(record(timestamp=timestamp)))
        missing = record()
        del missing["timestamp"]
        self.assertIsNone(trace.clean_record(missing))

    def test_skill_preload_span_retains_duration_and_discards_content(self):
        rows, invalid, truncated = read([
            record(stage="skill_preload", body="secret-canary", path="secret-canary"),
            record(stage="skill_preload", phase="end", outcome="completed", duration_ms=123,
                   body="secret-canary", path="secret-canary"),
        ])
        self.assertEqual(invalid, 0)
        self.assertFalse(truncated)
        self.assertEqual(len(rows), 2)
        result = trace.report(TURN, rows)
        self.assertEqual(result["steps"][0]["stage"], "skill_preload")
        self.assertEqual(result["steps"][0]["duration_ms"], 123)
        self.assertFalse(result["steps"][0]["incomplete"])
        self.assertNotIn("secret-canary", json.dumps(rows))
        self.assertNotIn("secret-canary", json.dumps(result))

    def test_counterpart_runtime_spans_remain_separate_from_model(self):
        values = []
        for index, stage in enumerate(["runtime_prepare", "runtime_start", "model"], 1):
            common = dict(service="nyxagent", stage=stage, span_id=f"{index:016x}",
                          body="secret-canary")
            values.extend([record(**common), record(**common, phase="end",
                           outcome="completed", duration_ms=index * 10)])
        rows, invalid, _ = read(values)
        self.assertEqual(invalid, 0)
        result = trace.report(TURN, rows)
        self.assertEqual([(s["stage"], s["duration_ms"]) for s in result["steps"]],
                         [("runtime_prepare", 10), ("runtime_start", 20), ("model", 30)])
        self.assertNotIn("secret-canary", json.dumps(rows))
        self.assertNotIn("secret-canary", trace.render_text(result))

    def test_clock_skew_is_not_used_as_duration(self):
        rows, _, _ = read([record(timestamp="2026-11-07T01:00:01Z"), record(phase="end", outcome="completed", duration_ms=5)])
        result = trace.report(TURN, rows)
        self.assertEqual(result["steps"][0]["duration_ms"], 5)

    def test_incomplete_and_unknown_are_partial(self):
        for values in [[record()], [record(), record(phase="end", outcome="unknown", duration_ms=0)]]:
            rows, _, _ = read(values)
            self.assertEqual(trace.report(TURN, rows)["coverage"]["incomplete_spans"], 1)

    def test_streamed_milestone_is_visible_without_confirmation(self):
        rows, _, _ = read([record(stage="channel", phase="milestone", outcome="streamed")])
        result = trace.report(TURN, rows)
        self.assertEqual(result["coverage"]["services_missing"], ["cma"])
        self.assertEqual(result["delivery"][0]["outcome"], "streamed")
        self.assertIn("channel milestone: streamed", trace.render_text(result))
        self.assertIn("no confirmation observed", trace.render_text(result))

    def test_one_confirmed_part_does_not_imply_complete_delivery(self):
        rows, _, _ = read([record(stage="channel_part", part_index=0), record(stage="channel_part", phase="end", outcome="confirmed", part_index=0)])
        result = trace.report(TURN, rows)
        self.assertIn("no confirmation observed for a complete send", trace.render_text(result))

    def test_gateway_transport_is_not_platform_confirmation(self):
        rows, _, _ = read([record(stage="gateway"), record(stage="gateway", phase="end", outcome="completed", http_status=200, duration_ms=10)])
        result = trace.report(TURN, rows)
        self.assertEqual(result["coverage"]["services_missing"], ["cma"])
        self.assertEqual(result["delivery"], [])
        self.assertIn("no confirmation observed", trace.render_text(result))

    def test_stream_and_record_limits(self):
        with patch.object(trace, "MAX_RECORDS", 1):
            rows, _, truncated = read([record(), record(phase="end")])
            self.assertEqual(len(rows), 1)
            self.assertTrue(truncated)
        with patch.object(trace, "MAX_BYTES", 4096):
            _, invalid, truncated = trace.read_records([io.BytesIO(b"x" * 10000)], TURN)
            self.assertEqual(invalid, 1)
            self.assertTrue(truncated)

    def test_unrelated_turns_and_invalid_json(self):
        stream = io.BytesIO(b"secret-canary\n" + json.dumps(record(turn_id=str(uuid.uuid4()))).encode())
        rows, invalid, _ = trace.read_records([stream], TURN)
        self.assertEqual(rows, [])
        self.assertEqual(invalid, 2)

    def test_cycle_is_bounded(self):
        rows, _, _ = read([record(parent_span_id="0000000000000001")])
        self.assertLess(len(trace.render_text(trace.report(TURN, rows))), 2000)


if __name__ == "__main__":
    unittest.main()
