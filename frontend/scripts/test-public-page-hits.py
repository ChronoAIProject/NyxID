#!/usr/bin/env python3
"""Tests for the streaming operator report."""
import importlib.util
from io import BytesIO
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("report", Path(__file__).with_name("report-public-page-hits.py"))
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


class PublicPageHits(unittest.TestCase):
    def test_only_minimal_known_records_count_and_repeats_are_hits(self):
        stream = BytesIO(
            b'{"event":"nyxid.public_page_hit","page":"en:docs"}\n'
            b'{"event":"nyxid.public_page_hit","page":"zh:pricing"}\n'
            b'{"event":"nyxid.public_page_hit","page":"en:docs"}\n'
            b'{"event":"nyxid.public_page_hit","page":"en:private"}\n'
            b'{"event":"nyxid.public_page_hit","page":"zh:pricing","ip":"private"}\n'
            b'{"event":"wrong","page":"en:docs"}\n'
            b'{"event":"nyxid.public_page_hit","page":[]}\n'
            b'{"malformed"\xff\n'
            b'127.0.0.1 - - [date] "GET /docs HTTP/1.1" 200 20\n'
            + b"x" * (report.MAX_RECORD_BYTES + 1)
            + b'{"event":"nyxid.public_page_hit","page":"en:docs"}\n'
        )
        self.assertEqual(report.tally(stream, {"en:docs", "zh:pricing"}),
                         {"total": 3, "pages": {"en:docs": 2, "zh:pricing": 1}})

    def test_inventory_is_finite_and_validated(self):
        with tempfile.TemporaryDirectory() as temp:
            labels = Path(temp) / "labels.json"
            labels.write_text('["en:docs","zh:pricing"]')
            self.assertEqual(report.load_labels(labels), {"en:docs", "zh:pricing"})
            for invalid in ('[]', '{}', '["en:?private"]', '["en:docs","en:docs"]'):
                labels.write_text(invalid)
                with self.assertRaises(ValueError):
                    report.load_labels(labels)
            labels.write_bytes(b" " * (report.MAX_LABEL_BYTES + 1))
            with self.assertRaises(ValueError):
                report.load_labels(labels)


if __name__ == "__main__":
    unittest.main()
