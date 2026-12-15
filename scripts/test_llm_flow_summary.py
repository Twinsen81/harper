"""Checks correlation and aggregation of local LLM diagnostics."""

import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location("flow_summary", Path(__file__).with_name("llm-flow-summary.py"))
FLOW = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(FLOW)


def event(stage, data, seq=1, run="run-a"):
    return {"event": "flow", "stage": stage, "data": data, "run": run, "seq": seq}


class FlowSummaryTests(unittest.TestCase):
    def test_scrolled_out_lints_are_not_reported_as_missing_geometry(self):
        report = FLOW.summarize([
            event("field_lints", {"app": "com.google.Chrome", "lints": [{}, {}], "rectangles": [], "geometry": {"clipped_rectangles": 2}}),
            event("field_lints", {"app": "com.linear", "lints": [{}, {}], "rectangles": [], "geometry": {"clipped_rectangles": 1}}),
        ])
        self.assertEqual(report["states_with_missing_geometry"], {"com.linear": 1})

    def test_preview_attempts_include_disabled_clicks_and_write_failures(self):
        report = FLOW.summarize([
            event("preview_render_input", {"decision": "frame_discarded"}),
            event("preview_render_input", {"decision": "waiting_for_llm_or_no_changes"}),
            event("preview_apply_blocked", {"reason": "waiting_for_llm"}),
            event("preview_apply_finished", {"outcome": "write_failed", "error": "private editor text", "duration_us": 900000}),
            event("preview_apply_finished", {"outcome": "written", "duration_us": 100000}),
        ])
        self.assertEqual(report["preview_all_apps"]["render_pass_decisions"], {"frame_discarded": 1, "waiting_for_llm_or_no_changes": 1})
        self.assertEqual(report["preview_all_apps"]["apply_outcomes"], {"waiting_for_llm": 1, "write_failed": 1, "written": 1})
        self.assertEqual(report["stage_timings_all_apps"]["preview_apply_finished.duration_us"]["p50_ms"], 500)
        self.assertNotIn("private editor text", json.dumps(report))

    def test_small_sample_p95_includes_the_slow_request(self):
        self.assertEqual(FLOW.percentile([1, 100], .95), 100)
        self.assertEqual(FLOW.percentile([], .95), 0)

    def test_write_confirmation_timings_do_not_expose_draft_text(self):
        report = FLOW.summarize([event("write_confirmation", {
            "expected": "private draft", "observed": "private reply",
            "duration_us": 650000, "matched": True,
        })])
        self.assertEqual(report["stage_timings_all_apps"]["write_confirmation.duration_us"]["p50_ms"], 650)
        self.assertNotIn("private draft", json.dumps(report))
        self.assertNotIn("private reply", json.dumps(report))

    def test_resource_summary_separates_request_and_idle_windows(self):
        def sample(active, cpu, footprint, cpu_samples=1):
            return event("resource_sample", {"request_window": active, "sampling_us": 5000,
                "system": {"memory_pressure_level": 2, "swap_used_bytes": 1024},
                "groups": [{"group": "lm_studio", "processes": 1, "cpu_samples": cpu_samples,
                            "memory_samples": 1, "cpu_percent": cpu, "footprint_bytes": footprint}]})
        result = FLOW.summarize([sample(False, 0, 100, 0), sample(False, 2, 200), sample(True, 150, 500)], "linear")["resources_all_apps"]
        self.assertEqual(result["samples"], 3)
        self.assertEqual(result["groups"]["lm_studio"]["idle_windows"]["cpu_mean_percent_one_core"], 2)
        self.assertEqual(result["groups"]["lm_studio"]["request_windows"]["cpu_mean_percent_one_core"], 150)
        self.assertEqual(result["groups"]["lm_studio"]["request_windows"]["footprint_peak_bytes"], 500)

    def test_requests_are_correlated_with_fields_and_newer_text(self):
        events = [
            event("field_snapshot", {"app": "com.linear", "field": 1, "text_id": "old", "text": "private draft"}),
            event("worker_scheduled", {"text_id": "old", "sentences": ["private draft"]}, seq=3),
            event("worker_batch_started", {"job_id": 3, "sentences": ["private draft"]}),
            event("check_started", {"check_id": 8, "sentences": ["private draft"]}),
            event("request_queued", {"check_id": 8, "request_id": 9, "pass": "first", "body": {"messages": [{"content": "private draft"}]}}),
            event("field_edit", {"app": "com.linear", "field": 1, "text_id": "new"}),
            event("request_finished", {"check_id": 8, "request_id": 9, "queue_us": 2000, "duration_us": 4000, "total_us": 6000, "response": "private reply", "usage": {"prompt_tokens": 30, "completion_tokens": 20}}),
            event("worker_batch_finished", {"job_id": 3}),
            event("cache_lookup", {"duration_us": 12, "hits": 4, "misses": 2}),
        ]
        report = FLOW.summarize(events, "linear")
        self.assertEqual(report["requests"], 1)
        self.assertEqual(report["queue"]["p50_ms"], 2)
        self.assertEqual(report["http"]["p50_ms"], 4)
        self.assertEqual(report["batches_with_newer_field_text"], 1)
        self.assertEqual(report["tokens"]["completion_tokens"], 20)
        self.assertEqual(report["cache_all_apps"], {"hits": 4, "misses": 2})
        self.assertNotIn("private draft", json.dumps(report))
        self.assertNotIn("private reply", json.dumps(report))
        self.assertEqual(FLOW.summarize(events, "slack")["requests"], 0)

    def test_sampled_poll_times_use_weighted_means_and_real_maxima(self):
        events = [event("field_metrics", {"app": "com.linear", "polls": 10, "chars": 30000, "total_read_us": 1000, "max_read_us": 300}),
                  event("field_metrics", {"app": "com.linear", "polls": 2, "chars": 10, "total_read_us": 2000, "max_read_us": 1200})]
        stats = FLOW.summarize(events)["apps"]["com.linear"]
        self.assertEqual(stats["mean_read_ms"], .25)
        self.assertEqual(stats["max_read_ms"], 1.2)
        self.assertEqual(stats["max_chars"], 30000)

    def test_reader_skips_incomplete_records_and_filters_dates(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder)
            (path / "2026-12-10.jsonl").write_text(json.dumps(event("old", {})) + "\n")
            (path / "2026-12-11.jsonl").write_text(json.dumps(event("new", {})) + '\n{"partial":')
            result = list(FLOW.read_events(path, "2026-12-11"))
            self.assertEqual([row["stage"] for row in result], ["new"])


if __name__ == "__main__":
    unittest.main()
