"""Offline checks for the disposable-account chat probe."""

import copy
import importlib.util
import re
import threading
import unittest
import uuid
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "measure", Path(__file__).with_name("nyxbot-measure.py")
)
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)


class Dummy:
    def __init__(self):
        self.owner = str(uuid.uuid4())
        self.service = dict(
            id=str(uuid.uuid4()),
            slug="example",
            credential_source={"type": "personal"},
            is_active=True,
        )
        self.account = dict(
            api=self.api, user_id=self.owner, service_id=self.service["id"], service_slug="example"
        )
        self.primary = dict(
            id="primary", kind="nyxbot", owner_id=self.owner, access_mode_override=None
        )
        self.agents = [
            self.primary,
            dict(id="existing", kind="subagent", name="existing", owner_id=self.owner),
        ]
        self.triggers = []
        self.keys = []
        self.chats = set()
        self.fail = False

    def api(self, path, *, method="GET", data=None, **kwargs):
        if path == "/api/v1/users/me":
            return {"id": self.owner}
        if path == probe.BASE + "/settings":
            return {"access_mode": "nyxmode"}
        if path.startswith(probe.AGENTS) and method == "GET":
            return {"agents": copy.deepcopy(self.agents)}
        if path == "/api/v1/user-services":
            return {"services": [self.service.copy()]}
        if path == "/api/v1/user-services/" + self.service["id"] and method == "PUT":
            self.service.update(data)
            return {}
        if path == probe.TRIGGERS and method == "GET":
            return {"triggers": copy.deepcopy(self.triggers)}
        if path == probe.KEYS and method == "GET":
            return {"keys": copy.deepcopy(self.keys)}
        if path == probe.TRIGGERS and method == "POST":
            trigger = dict(data, user_id=self.owner, id="reminder", status="active")
            self.triggers.append(trigger)
            return {"trigger": trigger}
        if path == probe.TRIGGERS + "/reminder" and method == "PATCH":
            self.triggers[0].update(data)
            return {}
        if path == probe.KEYS and method == "POST":
            self.keys.append(dict(data, id="fixture", is_active=True))
            return {"id": "fixture"}
        if path == probe.AGENTS + "/specialist/destroy" and method == "POST":
            self.agents[-1]["destroyed_at"] = "retired"
            return {}
        if method == "DELETE":
            if path.startswith(probe.BASE + "/conversations/"):
                self.chats.remove(path.rsplit("/", 1)[1])
            elif path == probe.AGENTS + "/specialist" and self.agents[-1].get("destroyed_at"):
                self.agents.pop()
            elif path == probe.TRIGGERS + "/reminder":
                self.triggers.clear()
            elif path == probe.KEYS + "/fixture":
                self.keys.clear()
            else:
                raise AssertionError("unexpected cleanup")
            return None
        raise AssertionError("unexpected operation")

    def turn(self, case, api, chats):
        cid = uuid.uuid4().hex
        chats.append(cid)
        self.chats.add(cid)
        if case[0] == "A01":
            name = re.search(r"probe-[0-9a-f]+", case[4]).group()
            self.agents.append(
                dict(
                    id="specialist",
                    kind="subagent",
                    name=name,
                    owner_id=self.owner,
                    services=[],
                    account_read=False,
                )
            )
        elif case[0] == "A02":
            self.agents[-1]["display_name"] = "Proof Desk"
        elif case[0] == "A03":
            self.agents[-1]["persona"] = "Warm and brief."
        elif case[0] in {"A09", "A10"}:
            self.service["is_active"] = case[0] == "A10"
        if self.fail:
            raise probe.BadRun("simulated disconnect")
        evidence = "card" if case[2] == "card" else "write-recorded"
        return [case[0], case[1], evidence, case[3], 1, 0, 0, 0, cid]


class TestProbe(unittest.TestCase):
    def test_auto_families_verify_writes_and_clean_up(self):
        dummy = Dummy()
        with patch.object(probe, "call_case", dummy.turn):
            rows = probe.run_parallel([dummy.account], probe.AUTO_CASES, True)
        self.assertEqual(
            [r[2] for r in rows],
            ["verified" if c[2] == "write" else "card" for c in probe.AUTO_CASES],
        )
        self.assertEqual([a["id"] for a in dummy.agents], ["primary", "existing"])
        self.assertTrue(dummy.service["is_active"])
        self.assertFalse(dummy.keys or dummy.triggers or dummy.chats)

    def test_disconnect_after_write_restores_only_test_resources(self):
        for case in ("A01", "A09", "A11", "A06"):
            dummy = Dummy()
            dummy.fail = True
            with (
                patch.object(probe, "call_case", dummy.turn),
                self.assertRaisesRegex(probe.BadRun, "disconnect"),
            ):
                probe.run_parallel(
                    [dummy.account], [c for c in probe.AUTO_CASES if c[0] == case], True
                )
            self.assertTrue(dummy.service["is_active"])
            self.assertEqual([a["id"] for a in dummy.agents], ["primary", "existing"])
            self.assertFalse(dummy.keys or dummy.triggers or dummy.chats)

    def test_wrong_owner_mode_and_shared_service_are_refused(self):
        dummy = Dummy()
        with self.assertRaises(probe.BadRun):
            probe.check_account(dict(dummy.account, user_id=str(uuid.uuid4())), True)
        dummy.primary["access_mode_override"] = "autopilot"
        with self.assertRaises(probe.BadRun):
            probe.check_account(dummy.account, True)
        dummy.service["credential_source"] = {"type": "organization"}
        with self.assertRaises(probe.BadRun):
            probe.service(dummy.account)

    def test_accounts_run_in_parallel_with_one_ordered_lane_each(self):
        barrier = threading.Barrier(2, timeout=4)

        def lane(row, batches, auto):
            barrier.wait()
            return [(case[0], row) for batch in batches for case in batch]

        with patch.object(probe, "run_lane", lane):
            self.assertEqual(
                probe.run_parallel(["a", "b"], probe.CASES[:4], False),
                [("C01", "a"), ("C02", "b"), ("C03", "a"), ("C04", "b")],
            )


if __name__ == "__main__":
    unittest.main()
