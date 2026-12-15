#!/usr/bin/env python3
"""Summarize local LLM flow diagnostics without printing draft or response text."""

import argparse
from collections import Counter, defaultdict
from datetime import date
import json
import math
from pathlib import Path
import statistics
import sys

DEFAULT_DIR = Path.home() / "Library/Application Support/harper-desktop/suggestion-log"


def percentile(values, fraction):
    ordered = sorted(values)
    if not ordered:
        return 0
    return ordered[min(len(ordered) - 1, max(0, math.ceil(len(ordered) * fraction) - 1))]


def read_events(folder, since):
    for path in sorted(folder.glob("*.jsonl")):
        if since and path.stem < since:
            continue
        with path.open(encoding="utf-8") as source:
            for number, line in enumerate(source, 1):
                try:
                    event = json.loads(line)
                    if isinstance(event, dict) and event.get("event") == "flow":
                        yield event
                except (ValueError, TypeError):
                    print(f"Skipping incomplete JSON: {path.name}:{number}", file=sys.stderr)


def summarize(events, app_filter=""):
    stages = Counter()
    text_apps, jobs, checks, batches = {}, {}, {}, {}
    current_fields, text_fields = {}, {}
    requests = {}
    field_samples = []
    resource_samples = []
    rejected = Counter()
    cache = Counter()
    dropped = defaultdict(int)
    changed_jobs = []
    timing_samples = defaultdict(list)
    missing_geometry = []
    preview_decisions, preview_outcomes = Counter(), Counter()
    for event in events:
        run, stage, data = event.get("run"), event.get("stage"), event.get("data", {})
        stages[stage] += 1
        dropped[run] = max(dropped[run], event.get("dropped_records", 0))
        if stage in ("field_snapshot", "field_edit"):
            key = (run, data.get("text_id"))
            field = (run, data.get("app"), data.get("field"))
            text_apps[key] = data.get("app", "unknown")
            text_fields[key] = field
            current_fields[field] = data.get("text_id")
        elif stage == "worker_scheduled":
            jobs[(run, event.get("seq"))] = data.get("text_id")
        elif stage == "worker_batch_started":
            batches[(run, tuple(data.get("sentences", [])))] = data.get("job_id")
        elif stage == "check_started":
            job = batches.get((run, tuple(data.get("sentences", []))))
            checks[(run, data.get("check_id"))] = job
        elif stage == "worker_batch_finished":
            text = jobs.get((run, data.get("job_id")))
            field = text_fields.get((run, text))
            if field and current_fields.get(field) != text:
                changed_jobs.append(text_apps.get((run, text), "unknown"))
        elif stage in ("request_queued", "request_started", "request_finished", "request_failed"):
            key = (run, data.get("request_id"))
            request = requests.setdefault(key, {"run": run})
            request.update({k: v for k, v in data.items() if k not in ("body", "response")})
            request["stage"] = stage
            if stage == "request_queued":
                request["input_chars"] = sum(len(message.get("content", "")) for message in data.get("body", {}).get("messages", []) if isinstance(message.get("content"), str))
        elif stage == "resource_sample":
            resource_samples.append(data)
        elif stage == "field_metrics":
            field_samples.append(data)
        elif stage == "field_lints" and data.get("lints") and len(data.get("rectangles", [])) + data.get("geometry", {}).get("clipped_rectangles", 0) < len(data["lints"]):
            missing_geometry.append(data.get("app", "unknown"))
        elif stage == "preview_render_input":
            preview_decisions[data.get("decision", "unknown")] += 1
        elif stage == "preview_apply_blocked":
            preview_outcomes[data.get("reason", "unknown")] += 1
        elif stage in ("prepare", "interpret", "cache_lookup", "worker_lookup", "write_finished", "write_confirmation", "preview_apply_finished"):
            if stage == "preview_apply_finished":
                preview_outcomes[data.get("outcome", "unknown")] += 1
            for name in ("duration_us", "document_us", "lookup_us"):
                if name in data:
                    timing_samples[f"{stage}.{name}"].append(data[name] / 1000)
            if stage == "cache_lookup":
                cache["hits"] += data.get("hits", 0)
                cache["misses"] += data.get("misses", 0)
            if stage == "interpret":
                for outcome in data.get("outcomes") or []:
                    if outcome.get("result") == "rejected":
                        rejected[outcome.get("value", "unknown")] += 1

    def matches(app):
        return not app_filter or app_filter.lower() in app.lower()

    selected = []
    for request in requests.values():
        run = request["run"]
        job = checks.get((run, request.get("check_id")))
        request["app"] = text_apps.get((run, jobs.get((run, job))), "unknown")
        if matches(request["app"]):
            selected.append(request)
    app_stats = defaultdict(lambda: Counter())
    for sample in field_samples:
        app = sample.get("app", "unknown")
        if matches(app):
            stats = app_stats[app]
            stats["polls"] += sample.get("polls", 0)
            stats["max_chars"] = max(stats["max_chars"], sample.get("chars", 0))
            for phase in ("read", "lint", "bounds"):
                stats[f"total_{phase}_us"] += sample.get(f"total_{phase}_us", 0)
                stats[f"max_{phase}_us"] = max(stats[f"max_{phase}_us"], sample.get(f"max_{phase}_us", 0))
    for app, stats in app_stats.items():
        for phase in ("read", "lint", "bounds"):
            stats[f"mean_{phase}_ms"] = stats[f"total_{phase}_us"] / max(stats["polls"], 1) / 1000
            stats[f"max_{phase}_ms"] = stats[f"max_{phase}_us"] / 1000

    def distribution(values):
        return {"count": len(values), "p50_ms": statistics.median(values) if values else 0, "p95_ms": percentile(values, .95), "max_ms": max(values, default=0)}

    resource_groups = {}
    for name in ("harper", "lm_studio"):
        periods = {}
        for active in (False, True):
            samples = [group for sample in resource_samples if bool(sample.get("request_window")) == active for group in sample.get("groups", []) if group.get("group") == name]
            cpu = [group["cpu_percent"] for group in samples if group.get("processes", 0) > 0 and group.get("cpu_samples") == group["processes"]]
            memory = [group["footprint_bytes"] for group in samples if group.get("processes", 0) > 0 and group.get("memory_samples") == group["processes"]]
            periods["request_windows" if active else "idle_windows"] = {
                "samples": len(samples), "cpu_samples": len(cpu),
                "cpu_mean_percent_one_core": statistics.mean(cpu) if cpu else None,
                "cpu_p95_percent_one_core": percentile(cpu, .95) if cpu else None,
                "cpu_max_percent_one_core": max(cpu, default=None),
                "footprint_peak_bytes": max(memory, default=None),
            }
        resource_groups[name] = periods
    resources = {
        "samples": len(resource_samples), "groups": resource_groups,
        "memory_pressure_levels": dict(Counter(str(sample.get("system", {}).get("memory_pressure_level", "unknown")) for sample in resource_samples)),
        "swap_peak_bytes": max((sample.get("system", {}).get("swap_used_bytes") or 0 for sample in resource_samples), default=0),
        "sampling_cost": distribution([sample["sampling_us"] / 1000 for sample in resource_samples if "sampling_us" in sample]),
    }

    return {
        "scope": app_filter or "all apps", "global_stages": dict(stages),
        "requests": len(selected), "failed_requests": sum(r["stage"] == "request_failed" or (r.get("status") or 0) >= 400 for r in selected),
        "queue": distribution([r["queue_us"] / 1000 for r in selected if "queue_us" in r]),
        "http": distribution([r["duration_us"] / 1000 for r in selected if "duration_us" in r]),
        "cache_all_apps": dict(cache), "resources_all_apps": resources,
        "request_passes": dict(Counter(r.get("pass", "unknown") for r in selected)),
        "tokens": {name: sum((r.get("usage") or {}).get(name, 0) for r in selected) for name in ("prompt_tokens", "completion_tokens")},
        "rejections_all_apps": dict(rejected), "dropped_records_all_apps": sum(dropped.values()),
        "preview_all_apps": {"render_pass_decisions": dict(preview_decisions), "apply_outcomes": dict(preview_outcomes)},
        "batches_with_newer_field_text": sum(matches(app) for app in changed_jobs),
        "states_with_missing_geometry": dict(Counter(app for app in missing_geometry if matches(app))),
        "apps": dict(app_stats), "stage_timings_all_apps": {stage: distribution(values) for stage, values in timing_samples.items()},
        "slowest_requests": sorted(selected, key=lambda r: r.get("total_us", r.get("duration_us", 0)), reverse=True)[:10],
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dir", type=Path, default=DEFAULT_DIR)
    parser.add_argument("--since", help="First local date, YYYY-MM-DD")
    parser.add_argument("--app", default="", help="App bundle id or part of it, such as linear")
    parser.add_argument("--json", action="store_true", help="Print aggregate metrics as JSON")
    args = parser.parse_args(argv)
    if args.since:
        try:
            date.fromisoformat(args.since)
        except ValueError:
            parser.error("--since must be YYYY-MM-DD")
    report = summarize(read_events(args.dir, args.since), args.app)
    if args.json:
        print(json.dumps(report, indent=2))
        return 0
    print(f"LLM flow: {report['scope']}; {report['requests']} requests; {report['failed_requests']} failed")
    for name in ("queue", "http"):
        timing = report[name]
        print(f"{name}: p50 {timing['p50_ms']:.1f} ms; p95 {timing['p95_ms']:.1f} ms; max {timing['max_ms']:.1f} ms")
    print(f"Request passes: {report['request_passes']}; tokens: {report['tokens']}")
    print(f"Sentence cache (all apps): {report['cache_all_apps']}; text cache clears: {report['global_stages'].get('worker_text_cache_cleared', 0)}; individual evictions: {report['global_stages'].get('worker_text_cache_evicted', 0)}")
    print(f"Batches whose field changed before completion: {report['batches_with_newer_field_text']} (results can still be reused)")
    print(f"Missing geometry states: {report['states_with_missing_geometry']}")
    print(f"Guard rejections (all apps): {report['rejections_all_apps']}; dropped records (all apps): {report['dropped_records_all_apps']}")
    print(f"Preview attempts (all apps): {report['preview_all_apps']}")
    resources = report["resources_all_apps"]
    print(f"Resources (all apps): {resources['samples']} samples; memory pressure levels {resources['memory_pressure_levels']}; swap peak {resources['swap_peak_bytes'] / 2**30:.2f} GiB")
    for group, periods in resources["groups"].items():
        for period, stats in periods.items():
            if not stats["samples"]:
                continue
            cpu = stats["cpu_mean_percent_one_core"]
            peak = stats["footprint_peak_bytes"]
            cpu_text = f"{cpu:.2f}% of one core" if cpu is not None else "unavailable (first sample or partial process data)"
            memory_text = f"{peak / 2**30:.2f} GiB footprint" if peak is not None else "unavailable"
            print(f"  {group} / {period}: {cpu_text}; peak {memory_text}")
    print(f"Sampler cost p95: {resources['sampling_cost']['p95_ms']:.2f} ms per five-second sample")
    for app, stats in sorted(report["apps"].items()):
        print(f"{app}: {stats['polls']} sampled polls; longest text {stats['max_chars']} chars")
        print("  " + "; ".join(f"{phase}: mean {stats[f'mean_{phase}_ms']:.2f} ms, max {stats[f'max_{phase}_ms']:.2f} ms" for phase in ("read", "lint", "bounds")))
    for stage, timing in sorted(report["stage_timings_all_apps"].items()):
        print(f"{stage} (all apps): p50 {timing['p50_ms']:.2f} ms; p95 {timing['p95_ms']:.2f} ms; max {timing['max_ms']:.2f} ms")
    for request in report["slowest_requests"][:5]:
        print(f"Slow request: {request['app']} / {request.get('pass')}: {request.get('input_chars', 0)} input chars; {request.get('response_chars', 0)} response chars; {request.get('total_us', 0) / 1000:.1f} ms total")
    return 0


if __name__ == "__main__":
    sys.exit(main())
