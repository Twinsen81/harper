#!/usr/bin/env python3
"""Summarize the suggestion log of Harper Desktop (unofficial LLM fork).

Harper Desktop writes the log when "Save a suggestion log (local only)" is on in
Settings > General. The log has one JSON object per line and one file per day
(YYYY-MM-DD.jsonl). See the "Suggestion log" section of LLM_FORK.md.

The script prints:
- for each source (each Harper rule and the AI check): the number of suggestions that were
  shown, applied, ignored, fixed differently, applied manually and gone;
- the AI suggestions that the user fixed differently or ignored, with the sentence, the
  suggestion, the model's reason and what the user wrote;
- a short summary of the AI checks and of "Fix all".

With --mode, it uses only the events of one mode: "llm_only" (the experiment "LLM finds all
errors") or "rules" (the normal mode).

It uses the Python standard library only.
"""

import argparse
import json
import statistics
import sys
from collections import Counter, defaultdict
from pathlib import Path

DEFAULT_DIR = Path.home() / "Library" / "Application Support" / "harper-desktop" / "suggestion-log"

# The table columns: (event name, column title).
COLUMNS = [
    ("shown", "shown"),
    ("applied", "applied"),
    ("ignored", "ignored"),
    ("fixed_differently", "fixed differently"),
    ("applied_manually", "applied manually"),
    ("gone", "gone"),
    ("added_to_dictionary", "to dictionary"),
    ("rule_disabled", "rule off"),
]

AI_SOURCE = "AI check"
AI_HIDDEN_SOURCE = "AI check (hidden)"

# The values of --mode. Events without a "mode" field come from the normal mode ("rules").
MODES = ["all", "rules", "llm_only"]


def parse_args(argv):
    parser = argparse.ArgumentParser(description="Summarize the Harper Desktop suggestion log.")
    parser.add_argument(
        "--dir",
        type=Path,
        default=DEFAULT_DIR,
        help=f"the log folder (default: {DEFAULT_DIR})",
    )
    parser.add_argument(
        "--since",
        metavar="YYYY-MM-DD",
        help="only events on this local date or later",
    )
    parser.add_argument(
        "--mode",
        choices=MODES,
        default="all",
        help='only events of this mode: "llm_only" (the experiment "LLM finds all errors") '
        'or "rules" (the normal mode). Default: all events',
    )
    args = parser.parse_args(argv)
    if args.since is not None and not is_date(args.since):
        parser.error(f"--since must be a date like 2026-12-08, not {args.since!r}")
    return args


def is_date(text):
    parts = text.split("-")
    return (
        len(text) == 10
        and len(parts) == 3
        and all(part.isdigit() for part in parts)
        and [len(part) for part in parts] == [4, 2, 2]
    )


def read_events(folder, since):
    """Returns the events of the log files in `folder`, oldest file first.

    Lines that are not JSON objects with an `event` and a `time` are skipped with a warning
    on stderr.
    """
    events = []
    for path in sorted(folder.glob("*.jsonl")):
        with path.open(encoding="utf-8") as file:
            for number, line in enumerate(file, start=1):
                line = line.strip()
                if not line:
                    continue
                try:
                    event = json.loads(line)
                except json.JSONDecodeError as error:
                    warn(f"{path.name}:{number}: skipped, not JSON ({error.msg})")
                    continue
                if (
                    not isinstance(event, dict)
                    or not isinstance(event.get("event"), str)
                    or not isinstance(event.get("time"), str)
                ):
                    warn(f"{path.name}:{number}: skipped, no event or time")
                    continue
                if since is not None and event["time"][:10] < since:
                    continue
                events.append(event)
    return events


def mode_of(event):
    """The mode of the highlighter when the event was logged."""
    return event.get("mode", "rules")


def warn(message):
    print(f"warning: {message}", file=sys.stderr)


def source_of(event):
    """The table row of a suggestion event."""
    if event.get("source") == "llm":
        return AI_HIDDEN_SOURCE if event.get("hidden") else AI_SOURCE
    return event.get("rule") or "(unknown rule)"


def counts_by_source(events):
    counts = defaultdict(Counter)
    names = {name for name, _ in COLUMNS}
    for event in events:
        if event["event"] in names:
            counts[source_of(event)][event["event"]] += 1
    return counts


def format_table(header, rows):
    widths = [max(len(str(row[i])) for row in [header, *rows]) for i in range(len(header))]

    def line(row):
        cells = [str(cell).ljust(widths[0]) if i == 0 else str(cell).rjust(widths[i]) for i, cell in enumerate(row)]
        return "  ".join(cells).rstrip()

    return "\n".join([line(header), line(["-" * width for width in widths]), *map(line, rows)])


def print_source_table(counts):
    print("Suggestions by source")
    if not counts:
        print("(no suggestion events)")
        return

    def order(source):
        # The AI rows first, then the Harper rules by name.
        return (source not in (AI_SOURCE, AI_HIDDEN_SOURCE), source)

    rows = [[source, *(counts[source][name] for name, _ in COLUMNS)] for source in sorted(counts, key=order)]
    total = ["total", *(sum(counts[source][name] for source in counts) for name, _ in COLUMNS)]
    print(format_table(["source", *(title for _, title in COLUMNS)], [*rows, total]))


def reason(event):
    message = event.get("message", "")
    return message.removeprefix("[LLM] ").strip()


def print_ai_feedback(events):
    print("AI suggestions that were fixed differently or ignored")
    feedback = [
        event
        for event in events
        if event.get("source") == "llm" and event["event"] in ("fixed_differently", "ignored")
    ]
    if not feedback:
        print("(none)")
        return

    for event in feedback:
        what = "ignored" if event["event"] == "ignored" else "fixed differently"
        print(f"- {event['time'][:16].replace('T', ' ')}  {what}  ({event.get('app') or 'unknown app'})")
        print(f"  sentence:   {event.get('sentence', '')}")
        print(f"  underlined: {event.get('text', '')}")
        print(f"  suggestion: {'; '.join(event.get('suggestions', [])) or '(none)'}")
        print(f"  reason:     {reason(event) or '(none)'}")
        if event["event"] == "fixed_differently":
            print(f"  user wrote: {event.get('new_text', '')}")


def print_ai_checks(events):
    checks = [event for event in events if event["event"] == "llm_check"]
    results = Counter(event.get("result", "unknown") for event in checks)
    durations = [event["duration_ms"] for event in checks if isinstance(event.get("duration_ms"), int)]
    parts = ", ".join(f"{name} {results[name]}" for name in ("correct", "fixed", "rejected", "failed"))
    line = f"AI checks: {len(checks)} sentences ({parts})"
    if durations:
        line += f", median time {round(statistics.median(durations))} ms"
    print(line)


def print_fix_all(events):
    outcomes = Counter(event.get("outcome", "unknown") for event in events if event["event"] == "fix_all")
    # A click with edits first logs "preview_shown", then its end: count each click once.
    previews = outcomes.pop("preview_shown", 0)
    total = sum(outcomes.values())
    details = ", ".join(f"{name} {count}" for name, count in sorted(outcomes.items()))
    line = f"Fix all: {total} clicks" + (f" ({details})" if details else "")
    if previews:
        line += f", {previews} previews"
    print(line)


def main(argv=None):
    args = parse_args(argv)
    if not args.dir.is_dir():
        print(f"No log folder at {args.dir}", file=sys.stderr)
        return 1

    events = read_events(args.dir, args.since)
    if args.mode != "all":
        events = [event for event in events if mode_of(event) == args.mode]
    period = f" since {args.since}" if args.since else ""
    mode = f" in mode {args.mode}" if args.mode != "all" else ""
    print(f"{len(events)} events{period}{mode} in {args.dir}")
    print()
    print_source_table(counts_by_source(events))
    print()
    print_ai_feedback(events)
    print()
    print_ai_checks(events)
    print_fix_all(events)
    return 0


if __name__ == "__main__":
    sys.exit(main())
