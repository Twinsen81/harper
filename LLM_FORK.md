# Harper with a local LLM (unofficial fork)

This fork of [Harper](https://github.com/Automattic/harper) adds an optional grammar check with
a language model that runs on your own Mac. Harper's rules stay in charge. The model finds
errors that rules cannot find, for example a wrong tense ("Yesterday we go to the office"),
and Harper shows them as normal suggestions with an "AI" label. Your text does not leave
your Mac.

It works in Harper Desktop (Slack, Messages, Mail and the other apps you turn on in Harper,
and Harper's own editor window) and in `harper-ls` (editors).

This is not an official Harper build. The Harper maintainers are building their own small
on-device models. Until those are ready, this fork uses a general model in LM Studio.

The branch is `llm-prototype`. It is regularly rebased on Harper's `master`. The last
rebase (December 2026) put it on Harper 3.3.0 with the new suggestion popup design.

What the fork adds to Harper Desktop:

- The AI check in the other apps (through the overlay popup) and in Harper's editor window.
- Dark mode: the editor window, the Settings window and the suggestion popup follow the
  macOS appearance (System Settings > Appearance), also when it changes while Harper runs.
- A warm-up of the model when Harper starts (see "The model").
- A fix for the position of the flyout card near the bottom of the screen.
- An optional local log of the suggestions and of what you did with them, with a summary
  script (see "Suggestion log"). It is off by default.
- No automatic updates (see "Update").

## Requirements

- A Mac with Apple Silicon and 24 GB of RAM or more. 32 GB or more is better.
- About 25 GB of free disk space (build tools, the build, and the model).
- Homebrew and the Xcode Command Line Tools.
- [LM Studio](https://lmstudio.ai) to run the model. The install script can install it.

## Install

```sh
git clone -b llm-prototype https://github.com/Twinsen81/harper.git harper-llm
cd harper-llm
scripts/install-llm-harper.sh --setup-model --enable-llm --setup-signing
```

The script:

1. Installs missing build tools (Rust, Node.js, pnpm, just, wasm-pack).
2. With `--setup-signing`: creates a self-signed code-signing certificate
   "Harper Local Signing" in the login keychain, if it is missing (valid for 10 years).
3. Builds Harper Desktop. The first build takes 10-20 minutes. If the certificate exists,
   the script signs the app with it; otherwise it signs the app ad hoc.
4. With `--setup-model`: installs LM Studio if necessary, downloads the recommended model,
   starts LM Studio's server and loads the model.
5. Quits Harper, replaces `/Applications/Harper.app` with this build and starts it.
   If the old app is signed with a developer Team ID (an official release is), the script
   first saves a copy at `~/Applications/Harper-official-backup.app`. It does this only
   once and never changes an existing copy. The old app also goes to a temporary folder.
6. With `--enable-llm`: turns on the AI check in Harper's settings.

Then:

1. Give Harper the Accessibility permission: System Settings > Privacy & Security >
   Accessibility. If Harper is already in the list, remove it with "-" and add
   `/Applications/Harper.app` again with "+". Without the permission, Harper shows no
   highlights in other apps.
   - With the signing certificate, you do this once. macOS identifies Harper by the app
     ID and the certificate, which stay the same in every build.
   - Without it, you must do this after each install. An ad-hoc signature identifies the
     app only by a hash of its binary, so macOS treats each new build as a different app.
2. Open Harper's Settings > General > "AI check (prototype)" and click
   "Test the connection". You should see the corrected test sentence in about 1-5 seconds.

Options of the script: `--build-only`, `--with-harper-ls` (also installs the language
server for editors), `--help`.

The signing certificate is only for this Mac. Its private key stays in the login keychain,
and only `codesign` may use it. To use another certificate (for example an Apple
Development certificate), set `HARPER_SIGNING_IDENTITY` to its name. To delete the
certificate: `security delete-identity -c "Harper Local Signing"`; later builds are then
signed ad hoc again.

## The model

| Your Mac | Model in LM Studio | Download |
|---|---|---|
| 32 GB of RAM or more | Gemma 4 12B, MLX 6-bit (`lmstudio-community/gemma-4-12B-it-MLX-6bit`) | 9.8 GB |
| 24 GB of RAM | Gemma 4 12B QAT, GGUF (`lmstudio-community/gemma-4-12B-it-QAT-GGUF`) | 7.2 GB |

The script chooses one from the RAM of your Mac. Results on a test set of 63 errors and 71
correct sentences: the 6-bit model found 95% of the errors and changed no correct sentence.
About 1 second per sentence on an M5 Max. On a base M3, expect several seconds per sentence.

LM Studio settings: context length 8192. Harper turns off the model's "thinking" in each
request, so you do not need to change it in LM Studio.

Warm-up: when Harper starts with the AI check on, it sends one short request to the model
server, so that LM Studio loads the model before your first real check. At login, Harper can
start before LM Studio's server. While the server cannot be reached, Harper sends the
request again every 3 seconds, for up to 90 seconds. If the warm-up fails, Harper writes
"failed to warm up the LLM model" and the reason to its standard error output (see
"Troubleshooting"). The AI check still works: the first check then loads the model.
Harper does not warm up the model again after the Mac wakes from sleep (not implemented yet).

Automatic server startup is on by default, including for settings saved before the option
existed. With the AI check on, Harper first checks whether the default local endpoint is
listening. If it is not, Harper runs `lms server start --port 1234 --bind 127.0.0.1` in the
background, then performs the existing warm-up. The CLI can wake LM Studio when it is not
running. It is found under `~/.lmstudio/bin` or on the executable search path, so starting
Harper from the Dock does not require your shell configuration. LM Studio's own
`autoStartOnLaunch` preference can remain off.

This also runs when the AI check or the startup option is enabled in Settings, and before
"Test the connection". Saving unrelated preferences does not send another warm-up. It
manages only `http://localhost:1234/v1/chat/completions` and its `127.0.0.1` equivalent;
remote servers, other ports and proxy URLs are left alone. It does not change LM Studio's
settings, install models, or stop an existing server when Harper quits or the option is
turned off. It is a startup action, not a continuous server watchdog. Startup failures and
warm-up results are in `~/Library/Logs/Harper/llm-server.log`, rotated at 1 MiB.

## Settings in Harper

Settings > General > "AI check (prototype)":

- **Check with a local language model**: on or off.
- **Start LM Studio server automatically**: on by default. Starts the default local server
  before the model warm-up, even if LM Studio's own automatic startup is off.
- **Endpoint**: `http://localhost:1234/v1/chat/completions` (LM Studio's default). Any server
  with the OpenAI chat completions API works, for example Ollama or llama.cpp's
  `llama-server`. Harper was tested with LM Studio. Ollama was tested with the eval only
  (see "Evaluations").
- **Model**: the model name in LM Studio, for example `google/gemma-4-12b`. If it is set,
  LM Studio loads the model on the first request. If it is empty, Harper uses the model that
  LM Studio has loaded.
- **Wait after typing**: the AI check starts after this time without changes. 600 ms is good.
- **LLM finds all errors (experiment)**: on by default. See "Experiment: LLM finds all errors".
- **Suggest more natural phrasing**: off by default. In other apps, the same request can also
  suggest a change to correct English with a clearly unnatural phrase or awkward word order.
  It does not aim to polish tone, formality, dialect, contractions or optional punctuation.

### Optional natural phrasing

Turn on "Suggest more natural phrasing" in Settings > General > AI check. Grammar keeps its
normal underlines. An orange circle with a pencil appears after a group of sentences when a
phrasing suggestion is available. Click the pencil to see the changed sentences in full, with
removed and inserted words marked. Click the preview to apply it; Escape or a click outside
closes it without changes. Grammar "Fix all" never applies optional phrasing changes.

Long text is split into paragraph groups of up to three sentences, targeting at most 480
characters. An individual long sentence stays intact. A group with a grammar error shows the
grammar error first; the unchanged phrasing results stay in the sentence cache. Only changed
ranges are written, preserving formatting and inline objects between them. The built-in
editor does not have the pencil UI; this setting applies to the overlay in other apps.

The model returns `kind: "natural"` in its existing grammar response. No extra request is sent
for phrasing alone, including no second pass. Grammar corrections retain their existing
second check. A phrasing result from that check is cached for the corrected sentence. The
proposed natural wording is also cached as checked, preventing immediate requests for more
variants after acceptance. The option is part of the cache key; turning it on checks text in
the new mode once. A longer answer can take more time, even with the same request count.

Phrasing suggestions use the existing protected-code, number, quote and negation checks,
also preserve user dictionary words, and reject punctuation-only or capitalization-only
polish. The model still makes judgment calls; these checks do not prove that a rewrite keeps
every nuance. Suggestions and accepted changes are recorded with rule `LocalLlmProofreading`
when the local suggestion log is on.

To turn off the AI check from a suggestion, use "Turn off AI check" in its popup.

### Experiment: LLM finds all errors

With this setting on and the AI check on, Harper's rules (also the spell check) make no
underlines in the other apps. Only the model finds errors:

- Each fix of the model is one underline. All underlines are red. A sentence that the model
  has not checked yet has no underline.
- A click on an underline shows the "Fix all" preview of the text field at once: each changed
  sentence in full, with the removed text struck through and the inserted text highlighted.
  A click on the preview text writes all fixes; Escape or a click outside the popup closes it
  without changes. While the model checks other sentences of the field, the preview
  shows the fixes that are ready and "Checking N more sentences...", and it adds the new fixes
  when they arrive.
- Below the preview: "Fix only: <new text>" writes only the fix of the clicked underline, and
  "Add to dict: <word>" adds the clicked word to your dictionary. "Add to dict" shows only for a fix
  that replaces one word with one other word that does not contain it. A fix that changes or
  removes a word of your dictionary is not shown. A fix that keeps the word, for example
  "need book" to "need a book" with "book" in your dictionary, is shown.
- The request to the model names the words of your dictionary that its sentences contain:
  "These words are correct; keep them unchanged: flg, Notr." The model then does not change
  them, but it can still fix the words around them ("an Xbox", "The Jiras is open"). This adds
  only a few input tokens; in a test with 8 sentences the answer was not slower. After
  "Add to dict", the sentences with the word are checked again.
- Corrections replace only their changed ranges. Text between corrections, including bold
  text, links and mentions, stays in the editor. Undo grouping depends on the editor; you
  may need one Undo per correction.
- Escape, a click outside and a change of the text close the popup and write nothing.

When the AI check is off, or when the last request could not connect to the model server or
timed out, Harper uses its rules as before, also with the setting on. A bad answer of the model
does not change the mode. Harper sends the sentences again after 10 seconds, also without a
change of the text, and uses only the model again after the first answer. Harper writes each change of the mode to its log
("Lint mode: ..."). Harper's editor window does not use the experiment. With the setting off,
Harper works as before.

Settings > General > "Suggestion log (prototype)":

- **Save a suggestion log (local only)**: on or off. Off by default. See "Suggestion log".

## Suggestion log

With "Save a suggestion log (local only)" on, Harper Desktop saves each suggestion in the
other apps (Harper's rules and the AI check) and what you did with it. It also saves detailed
flow diagnostics to find slow or missed checks. Harper's editor window is not logged.

The log is in `~/Library/Application Support/harper-desktop/suggestion-log/`, one file per
day (`YYYY-MM-DD.jsonl`, one JSON object per line). Harper deletes files that are older than
30 days when it starts.

**Privacy**: the log contains complete text-field snapshots, edits, LLM request bodies and raw
server replies in plain text, including replies whose fixes were rejected. The log stays on your Mac. Harper never sends
it anywhere. To delete it, turn the setting off, then run:

```sh
rm -r "$HOME/Library/Application Support/harper-desktop/suggestion-log"
```

The events (the `event` field of each line):

- `flow`: diagnostics with a process `run`, sequence `seq`, `stage`, and `data`. Each run has
  its own ids. `dropped_records` counts records lost when the background writer's queue was full.
  Other suggestion events keep their existing format.

- `shown`: a suggestion appears for the first time. It has the app's bundle id, the source
  (`harper` with the rule name, or `llm`), the sentence, the place of the underlined text in
  the sentence, the underlined text, all suggestions and the message (for the AI check, its
  reason). `hidden: true` marks an AI fix that the overlay does not show, because one of
  Harper's suggestions covers the same text. The same suggestion in the same sentence is
  logged once (until Harper restarts).
- `applied` (`how`: `popup` or `fix_all`), `ignored`, `added_to_dictionary` (with the word) and
  `rule_disabled` (also "Turn off AI check"): the popup actions.
- `fix_all`: "Fix all" first shows a preview of the changed sentences, and writes only after
  a click on the preview text. A click with edits gives `preview_shown` (with the edits), then
  one event for its end: `written` (a click on the preview text, with the edits),
  `preview_cancelled` (Escape or a click outside, with the edits) or `write_failed`. A click that ends without a preview gives one
  event with the reason: `nothing_to_fix`, `text_changed` (also when the text changes while the
  preview is open), `cancelled` (closed while waiting for the AI check) or `busy`.
- `fixed_differently`: you changed the underlined text by hand to a text that is not a
  suggestion (`new_text`). This is the most useful signal for a wrong suggestion.
- `applied_manually`: you typed one of the suggestions by hand.
- `gone`: the underlined text was deleted (`deleted`), the text field became empty, for
  example after you sent a chat message (`cleared`), or an edit changed text outside the
  sentence (`changed_too_much`).
- `llm_check`: one per AI check of a sentence: `correct`, `fixed` (with the fixes), `rejected`
  (a guard rejected the model's change; `rejected` has the guard) or `failed` (with the error),
  and `duration_ms`. The time is the time of the request for the whole batch of sentences,
  with the wait for an earlier request.

In the mode of "LLM finds all errors", each line also has `"mode": "llm_only"`. Lines without
`mode` come from the normal mode (Harper's rules and the AI check). In the LLM-only mode, a
click on an underline gives a `fix_all` click (`preview_shown`, then its end); "Fix only" gives
`applied` and "Add to dict" gives `added_to_dictionary`, each followed by
`preview_cancelled`.

How the manual edits are found: when the text of the same text field changes and the edit
touches an underlined text, Harper waits until the text has not changed for 3 seconds while the
field is on screen. Then it compares the new text with the suggestions. When the field becomes
empty first, Harper compares at once. A suggestion that leaves the screen because you moved
to another app or field is not `gone`, and the 3 seconds start again when you come back (after
2 seconds without a read of the field). A suggestion that disappears without an edit of its
text (for example after an edit of another word, or after a new AI check) gives no event, also
when the field becomes empty. After 6 seconds off screen it is withdrawn: a later edit of its
text gives no event. When the same suggestion comes back at its place, Harper tracks it again
without a second `shown`. When the same rule shows another suggestion at its place, the new one
replaces it at once. When the whole text of a field changes to an unrelated text (for example another Slack
channel), Harper forgets its suggestions without events.

Summary script (Python 3 standard library only):

```sh
python3 scripts/suggestion-log-summary.py
python3 scripts/suggestion-log-summary.py --since 2026-12-08
python3 scripts/suggestion-log-summary.py --dir scripts/testdata/suggestion-log
python3 scripts/suggestion-log-summary.py --mode llm_only
```

`--mode llm_only` or `--mode rules` counts only the events of one mode (see "Experiment: LLM
finds all errors"), so that the two modes can be compared.

It prints a table with the number of suggestions per source (each Harper rule, the AI check,
and the hidden AI fixes) that were shown, applied, ignored, fixed differently, applied
manually or gone, then the AI suggestions that you fixed differently or ignored (sentence,
suggestion, reason, what you wrote), then a summary of the AI checks and of "Fix all". Lines
that are not valid are skipped with a warning.

### Flow diagnostics

The same toggle controls the detailed trace. There are no extra model requests for logging.
Full field text is saved once, followed by exact character-based edit deltas. Unchanged
frames do not repeat it. Read, lint and geometry costs are sampled once per second per field.

`field_snapshot`, `field_edit`, `field_lints` and `field_metrics` link the app and field to a
content `text_id`. They record text and UTF-16 lengths, lint spans, drawn rectangles, missing
geometry and fallback static-text node counts. This helps diagnose long formatted drafts
where text can be read but an underline cannot be placed.

`worker_lookup`, `worker_scheduled` and `worker_batch_*` record document construction,
debounce age, skipped short sentences, background waits and individual text-cache evictions. Batch
`job_age_us` includes earlier batches of the same job; request `queue_us` measures only the
wait for the model request slot.
`cache_lookup` and `cache_store` record cache hits, misses and generations.

`request_queued`, `request_started` and `request_finished` share a `request_id`; a `check_id`
joins the first pass, second pass and echo retries. They record exact request bodies and raw
response JSON, HTTP status, token usage when supplied, byte and character counts, queue wait
and HTTP time. `headers_us` is time until HTTP headers, not time to the first token; requests
are not streamed. `prepare` and `interpret` record processing time, outcomes and guard reasons.
Serialization and request-enqueue logging costs are recorded separately.
`write_started` and `write_finished` record correction ranges, replacement text, costs and
errors. A successful write means the handler returned successfully; subsequent field edits
show what the editor actually accepted.
For "Fix all", `write_confirmation` also records expected and observed text, readback time,
whether they match, and smart-quote substitutions. Each correction, including the last, must
appear in the editor before the batch succeeds. The editor gets up to two seconds per edit;
only smart quotes can differ. The next correction uses the actual confirmed text. Words,
spaces and line breaks must match. Selection requests retry for up to one second and must
still confirm the selected range and text before typing. Only the changed ranges are written.
An LLM-only preview cannot be applied while it is still checking other sentences.

Overlay markers and their mouse hit regions are clipped to the text field's visible frame.
Chromium reports unclipped text-range positions, even above or below a scrolled editor.
The highlighter reads the frame once per field read and keeps the original glyph rectangle
for painting, so an off-screen underline is not moved onto the viewport edge. A successful
text read with no current rectangles clears the overlay, including a mix of clipped markers
and ranges with unavailable geometry. Earlier rectangles must not survive that read. A failed
text read can still retain the previous display for the same focused field.
Geometry diagnostics include `visible_bounds` and `clipped_rectangles`; intentionally hidden
markers do not count as missing geometry in the flow summary.

Preview clicks have a separate trace, including clicks that do not become an action:

- `preview_opened`, `preview_updated` and `preview_closed` describe the preview's lifetime,
  pending sentence count and close reason. Geometry changes produce `preview_bounds_invalidated`.
- `preview_input` records each primary-button press and release received by the native overlay
  or passive mouse monitor, its screen position, hit target and input-routing state.
  Native records include the adapter's prior pointer state, synchronized position, number
  of queued egui buttons, render eligibility and every overlay window's bounds. A consumed
  flag alone does not establish that the adapter queued a button.
- `preview_render_input` records the button events egui received, the sentence and clipping
  bounds in window coordinates, whether applying was enabled, the candidate action and whether
  egui discarded that layout pass. A click while sentences are pending cannot apply the preview.
- `preview_action`, `preview_apply_requested`, `preview_apply_blocked` and
  `preview_apply_finished` distinguish dispatch, a refused attempt, a missing current writer,
  a write error and a successful confirmed write. They include the write duration and error.

Follow `preview_id` through the session, `input_id` from press to action, and `apply_id` through
the write attempt. Native `write_started`, `write_finished` and `write_confirmation` carry
these three IDs in `preview_apply`; other writes have no preview context. A render pass can
coalesce or replay input, so it also lists pending physical `input_ids` and raw button events.
Only input or state changes produce records, not idle frames. These routing records contain
no draft text and also appear in `~/Library/Logs/Harper/highlighter.log` when suggestion logging
is off. Full native write details still require the local suggestion log.

Display changes retire windows for disconnected monitors before creating replacement overlays.
macOS can move an old monitor's window onto a live display; keeping that window can send clicks
to a different egui context from the one drawing the popup. Each connected monitor keeps one
overlay. Button events also synchronize the adapter's cursor position before the click, because
a click-through window may receive buttons without preceding native cursor-motion events.

The performance summary prints metrics without draft or response text:

```sh
python3 scripts/llm-flow-summary.py --since 2026-12-11
python3 scripts/llm-flow-summary.py --app linear --since 2026-12-11
python3 scripts/llm-flow-summary.py --json
```

App filtering applies to attributed requests and field metrics; global processing and cache
statistics are labeled separately. Requests with no captured source field, including warm-up
or external checks, are attributed to `unknown`. A batch whose field changed before completion
is a candidate for investigation; unchanged sentences can still reuse its results.

### Resource samples and reuse

While the suggestion log is on, a macOS background thread records `resource_sample` every
five seconds, also while no field is being edited. Turning the log off stops sampling.
The sampler records its own collection cost and keeps no strong reference to the logger
between samples.

Samples group the installed Harper app and highlighter separately from LM Studio and its
model-worker processes. CPU is the change in process CPU time over the sample interval:
100% means one full CPU core, so multithreaded work can exceed 100%. A host-normalized value
is also recorded. The first sample has no CPU baseline and is not included in CPU averages.
Resident memory and physical footprint use
[Apple's `proc_pid_rusage` fields](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/resource.h).
Footprint, resident bytes, process identities, memory pressure, swap usage, load averages
and core count are saved. Process arguments and environment variables are not read.

Request ids and counters mark intervals that overlap an observed Harper request, including
short requests that finish between samples. These are correlations: LM Studio may also
serve other clients. System pressure and swap include every app on the Mac. GPU utilization
is not sampled. The summary compares request and idle windows globally, even with `--app`.
The five-second measurements can miss brief memory peaks.

LLM results are already cached by sentence, model, dialect, prompt version and dictionary
context, across apps. Native bold or italic changes that leave the plain text unchanged do
not send another request. Leading or trailing whitespace that leaves the extracted sentence
unchanged also reuses its result; lint positions are mapped to the current document. Changes
to sentence structure, protected code or checked words can require a new check.

Recent document lookups keep 64 text states and evict one least-recently-used entry when
full. Losing a document lookup does not discard the shared 5,000-entry sentence-result cache.
Returning to a process whose Accessibility activation was verified skips the initial
three-second settling delay. The broker still reads the current field and checks current
geometry; it does not reuse old screen coordinates or assume that a draft stayed unchanged.

## Update

Use the install script or `pnpm tauri build` for an installed app. A direct
`cargo build --release` can leave Tauri in development mode, loading the UI from
`http://localhost:1420`. The highlighter still runs, but Settings and the editor can be blank
when no development server is running. The install script now runs the executable's
`check-bundle` subcommand before installation. It verifies production mode, embedded HTML,
and the bootstrap modules referenced by that HTML, without opening a window. A failed check
stops installation. This verifies packaging; it does not replace a UI runtime check.

```sh
cd harper-llm
git pull --rebase
scripts/install-llm-harper.sh
```

This build never updates itself. An official Harper update would replace it, so the updater
is turned off. "Check for updates" in the settings only shows how to update.

## Go back to the official Harper

If the install script saved the official app (step 4 of "Install"):

```sh
osascript -e 'quit app "Harper"'
pkill -f "Harper.app/Contents/MacOS/harper-desktop"
rm -rf /Applications/Harper.app
ditto ~/Applications/Harper-official-backup.app /Applications/Harper.app
open /Applications/Harper.app
```

`ditto` keeps the maintainers' signature. Then give Harper the Accessibility permission
again (turn the switch off and on). The official app updates itself to the newest official
release. When you no longer need the copy, delete `~/Applications/Harper-official-backup.app`.

Without the copy: delete `/Applications/Harper.app` and install the official Harper from
https://writewithharper.com.

Your Harper settings and dictionary stay in both cases
(`~/Library/Application Support/harper-desktop/`). The official app ignores the fork's AI
check settings. The login item (`~/Library/LaunchAgents/Harper.plist`) starts
`/Applications/Harper.app`, so it starts the restored app without a change.

## Troubleshooting

- **No AI suggestions at all.** Check that LM Studio's server runs (`lms server status`) and
  that "Test the connection" works. Check that the app is turned on in Harper's integrations.
- **The first check after a pause takes very long.** The model was moved out of memory.
  Close memory-heavy apps, or use the smaller model. After the Mac wakes from sleep,
  Harper does not warm up the model, so the first check can be slow.
- **The model is not loaded after Harper starts.** Look for "failed to warm up the LLM
  model" in Harper's output: quit Harper, run
  `/Applications/Harper.app/Contents/MacOS/harper-desktop` in Terminal, and read the lines
  that it prints. The usual reasons: LM Studio's server did not start within 90 seconds,
  or the model name in Harper's settings is wrong.
- **Highlights do not appear in any app.** The Accessibility permission is missing, or it
  belongs to an older ad-hoc build. Remove Harper from the list in System Settings and add it
  again.
- **Highlights stop, for example after sleep or a screen lock.** Read the highlighter log,
  `~/Library/Logs/Harper/highlighter.log` (also in Console.app under "Log Reports"). It
  shows when the highlighter started, how it ended (exit status, or the place of a panic)
  and each automatic restart. Harper starts a highlighter that exits by itself again after
  1, 2 and 5 seconds. After the fourth exit in one minute it stops trying; then click
  "Toggle Service" in the menu bar menu. The log holds no text that you type. It is at most
  1 MB; the older part moves to `highlighter.log.1`.
- **The build fails.** Run `scripts/install-llm-harper.sh --build-only` and read the first error.

## For AI agents: setting this up for a user

Follow these steps exactly. Ask the user before each step that needs their action (marked
USER). Do not change other settings on the user's Mac.

1. Check the Mac:
   - `uname -m` must print `arm64`.
   - `sysctl -n hw.memsize`: 24 GB (25769803776) or more. With less, tell the user that the AI
     check will be slow or will not work, and stop unless they want to continue.
   - `xcode-select -p` must succeed. If not, USER: run `xcode-select --install` and finish
     the dialog.
   - `brew --version` must succeed. If not, USER: install Homebrew from https://brew.sh.
2. Clone and run the script (it takes 10-30 minutes; run it with a long timeout):

   ```sh
   git clone -b llm-prototype https://github.com/Twinsen81/harper.git harper-llm
   cd harper-llm
   scripts/install-llm-harper.sh --setup-model --enable-llm --setup-signing
   ```

   - If the script stops with "Open LM Studio once": USER: open LM Studio, close its
     welcome screens, then run the script again.
   - If it prints "No Harper settings yet": USER: open Harper and finish its setup, then run
     `scripts/install-llm-harper.sh --enable-llm` with `HARPER_LLM_MODEL` set to the model
     name that the first run printed (`google/gemma-4-12b` or `google/gemma-4-12b-qat`).
3. Check the model server:

   ```sh
   ~/.lmstudio/bin/lms ps
   curl -s http://localhost:1234/v1/chat/completions -H 'Content-Type: application/json' \
     -d '{"messages":[{"role":"user","content":"Fix: Yesterday we go to the office."}],"reasoning_effort":"none","max_tokens":40}'
   ```

   `lms ps` must list the model. The answer must contain "went".
4. Check the whole pipeline (optional, about 1 minute):

   ```sh
   cargo run --release -p harper-llm --example check -- "Yesterday we go to the office and fix the build."
   ```

   The output must show fixes "went" and "fixed".
5. USER: give Harper the Accessibility permission (System Settings > Privacy & Security >
   Accessibility; if Harper is already in the list, remove it and add it again), then type
   "Yesterday we go to the office" in an app that Harper checks, for example Notes or Slack,
   and wait about 2 seconds. "go" must get a suggestion with the
   label "AI".
6. Tell the user:
   - how to update (the "Update" section);
   - that this build does not update itself;
   - that with the signing certificate the Accessibility permission stays after an update,
     and without it they must give the permission again after each install;
   - how to go back to the official app (the "Go back to the official Harper" section);
   - that LM Studio must run, with its server started, for the AI check. LM Studio has
     options to start at login and to start its server automatically; show the user where
     they are in the installed LM Studio version.

Do not push to this repository, and do not open pull requests against
`Automattic/harper` from this branch.

## Evaluations

The test set has 63 sentences with an error and 71 correct sentences
(`harper-llm/eval/fixtures/`). Run it with
`cargo run --release -p harper-llm --example eval -- --model <id> --endpoint <url>`.

### Ollama

Tested in December 2026 with Ollama 0.40.21 (`brew install ollama`) on an M5 Max with 48 GB
of RAM, against LM Studio's Gemma 4 12B MLX 6-bit in the same session. The Ollama server ran
with `OLLAMA_FLASH_ATTENTION=1 OLLAMA_KV_CACHE_TYPE=q8_0 ollama serve`. Homebrew's
`brew services` definition for Ollama sets the same two values. A plain `ollama serve` uses an
f16 KV cache; that was not tested.

| Server and model | Download | Memory | Correct fixes | False positives | Median per batch | Total |
|---|---|---|---|---|---|---|
| LM Studio, `google/gemma-4-12b` (MLX 6-bit) | 9.8 GB | 9.8 GB (model size only) | 60 of 63 | 0 of 71 | 3.7-4.1 s | 55-78 s |
| Ollama, `gemma4:12b-mxfp8` (MLX 8-bit) | 13 GB | 21-22 GB | 61 of 63 | 0 of 71 | 1.7-3.5 s | 31-58 s |
| Ollama, `gemma4:12b` (MLX 4-bit, nvfp4) | 7.7 GB | 18 GB | 58-59 of 63 | 0 of 71 | 1.5-1.8 s | 22-31 s |
| Ollama, `gemma4:12b-it-q8_0` (GGUF, llama.cpp) | 13 GB | 13 GB | 59 of 63 | 2 of 71 | 5.0-5.5 s | 76-77 s |

Memory values:

- LM Studio: the SIZE column of `lms ps` (context length 8192). It is the model file size
  (`lms ls` shows the same 9.76 GB) and does not include runtime buffers. The memory of the
  LM Studio process was not measured.
- Ollama: the SIZE column of `ollama ps`, which shows context length 32768 for all three
  builds. For the GGUF build, the llama.cpp runner started with `-c 32768` and logged
  12067 MiB for the model, 545 MiB for the context and 191 MiB for computation. For the two
  MLX builds, the MLX runner logged `context_length=262144`, loaded a draft model (a small
  second model for speculative decoding) and reserved a 4 GiB workspace. On the MLX builds,
  `ollama ps` shows 8-10 GB more than the download size. How this splits between the draft
  model, the workspace and the context was not measured. The effect of
  `OLLAMA_CONTEXT_LENGTH` on memory was not measured.

- **Thinking**: `"reasoning_effort": "none"` (Harper's default) turns off Gemma 4's thinking
  in Ollama's OpenAI-compatible endpoint too: 10-11 output tokens and no reasoning text. With
  the field omitted, the model thinks (170-188 output tokens), and in the test run 15 of 18
  batches failed with an empty answer. `"think": false` did not turn off thinking on this
  endpoint.
- **Quality**: Ollama has no 6-bit build. The MLX 8-bit build (`gemma4:12b-mxfp8`) found 61 of
  63 errors with no false positive (LM Studio 6-bit: 60 of 63). The GGUF 8-bit build changed
  two correct British spellings ("colour", "organised") to American spellings.
- **Speed**: the MLX builds in Ollama were faster than LM Studio. The GGUF build was slower.
  The server unloaded a model after 5 minutes without requests (`OLLAMA_KEEP_ALIVE:5m0s` in
  the server log). The first request after `ollama stop` took 4.9-11.0 s.
- Other agents ran cargo builds during the measurements. The times vary by up to 2x between
  runs; the cause was not measured.

To use Ollama: `brew install ollama`, then `brew services start ollama` (starts the server now
and at login) or `OLLAMA_FLASH_ATTENTION=1 OLLAMA_KV_CACHE_TYPE=q8_0 ollama serve` (only for
this session), then `ollama pull gemma4:12b-mxfp8`. In Harper, set the endpoint to
`http://localhost:11434/v1/chat/completions` and the model to `gemma4:12b-mxfp8`. The install
script still sets up LM Studio.

The models of this test are kept on the test Mac: `gemma4:12b-mxfp8` (13 GB), `gemma4:12b`
(7.7 GB) and `gemma4:12b-it-q8_0` (13 GB), 33 GB in `~/.ollama/models`. To remove them, start
the server and run `ollama rm gemma4:12b gemma4:12b-mxfp8 gemma4:12b-it-q8_0`, or delete
`~/.ollama/models` without the server. Then `brew uninstall ollama` removes Ollama.

### LanguageTool

Tested in December 2026 with LanguageTool 6.8 (`brew install languagetool`, which also
installs OpenJDK 17.0.21.1 and other dependencies, see below) on the same Mac, as a separate
local server:
`JAVA_HOME=/opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home languagetool-server --config /opt/homebrew/etc/languagetool/server.properties --port 8081`.
The `languagetool-server` script uses `$JAVA_HOME` if it is set, so set it to Homebrew's
OpenJDK 17 to run the same Java as this test. The config file is empty, so the server ran
without the n-gram data and without fastText. The requests used the default level (not `picky`).
Run the test with `cargo run --release -p harper-llm --example eval -- --languagetool`. It sends
each item as plain text to `http://localhost:8081/v2/check` with `language=en-US` (one request
per item) and applies the first replacement of each match. Nothing from LanguageTool is in
the repository.

| Checker | Correct fixes | Wrong fixes | False positives | Precision | Recall | Harper or checker | Time |
|---|---|---|---|---|---|---|---|
| LanguageTool 6.8, en-US | 30 of 63 | 4 | 4 of 71 | 78.9% | 47.6% | 54.0% | 6.1-8.4 ms median per item |
| LM Studio, `google/gemma-4-12b` (from the Ollama test) | 60 of 63 | 0 | 0 of 71 | 100% | 95.2% | 96.8% | 3.7-4.1 s median per batch of 8 |

- **Quality**: LanguageTool found 30 of the 63 errors. Harper flags 22; Harper or LanguageTool
  together flag 34 (54.0%), so LanguageTool adds 12 errors to Harper's rules. Gemma 4 12B
  together with Harper flags 61 (96.8%). The four runs gave the same result for every item.
- **False positives**: "colour" and "organised, centre" (British spellings, with `en-US`),
  "we was right" inside a quotation, and "backoff" changed to "back off".
- **Wrong fixes**: two come from Markdown, because the test sends the Markdown items as plain
  text (`pnpm` in inline code became `ppm`, and a `$...$` formula was changed). LanguageTool's
  annotated text input (the `data` parameter, which can mark Markdown as markup) was not
  tested. The other two
  are "They was" changed to "They are" (the sentence needs "were") and "we studying" changed
  to "we're studying" with "cafe" changed to "café".
- **By error type** (the `type` field of the fixtures): agreement 5 of 14 fixed, tense 1 of 7,
  missing word 1 of 5, comma splice and run-on 0 of 4, wrong word 6 of 10 (missed:
  their/they're, weather/whether, principle/principal, compliment/complement), verb form 4 of 5,
  extra word 1 of 2, Markdown 3 of 7. All 9 errors of the types repeated word, pronoun, preposition, comparative
  and article were fixed.
- **Speed**: 140 requests took 0.9-3.0 s in total. The first request after a server start took
  1.7 s (measured once, in the first `-Xmx512m` run). The first request of a run on a server
  that had already answered took 11-23 ms.
- **Memory**: the resident memory (RSS, `ps -o rss= -p <pid>`) of the Java process. With the
  default heap limit (no `-Xmx`; Java set the limit to 1/4 of the RAM, 12 GiB on this Mac):
  896 MiB after two test runs. With `JDK_JAVA_OPTIONS=-Xmx512m`: 433 MiB after the start and
  717 MiB after two test runs, with the same results. Smaller limits were not tested.
- **N-gram data**: not tested. The base result is far below the LLM, so the 8 GB download was
  not used. The n-gram data targets confusions such as their/they're; its effect on this test
  was not measured.

LanguageTool is fast and small, but on this test it finds about half of the errors that
Gemma 4 12B finds and it changes correct sentences. It is not integrated into Harper.

`brew install languagetool` changed more than LanguageTool. It newly installed `openjdk@17`
17.0.21.1, `harfbuzz` 15.2.0, `graphite2` 1.3.15 and `icu4c@79` 79.1 (85 MB) as dependencies.
It also upgraded `little-cms2` 2.19.1 to 2.20, `brotli` 1.2.0 to 1.2.1, `freetype` 2.14.3 to
2.15.0, `libunistring` 1.4.2 to 1.5, `fontconfig` 2.18.3 to 2.18.4, `xorgproto` 2025.1 to
2026.1, `libx11` 1.8.13 to 1.8.14, `libxrender` 0.9.12 to 0.9.13, `cairo` 1.18.4 to 1.18.6 and
`jpeg-turbo` 3.2.0 to 3.2.1. To remove LanguageTool: `brew uninstall languagetool`. Homebrew
7 (7.0.19 on the test Mac) removes unused dependencies on uninstall unless
`HOMEBREW_NO_AUTOREMOVE` is set (`Library/Homebrew/cmd/uninstall.rb`). On the test Mac,
`brew uses --installed` shows that only `languagetool` and `openjdk@17` use the four new
dependencies, so the uninstall also removes `openjdk@17`, `harfbuzz`, `graphite2` and
`icu4c@79` (this was not run). Set `HOMEBREW_NO_AUTOREMOVE=1` to keep them. The upgrades stay;
the old versions are still in `/opt/homebrew/Cellar` (`brew list --versions` shows both).

## How it works

See `harper-llm/README.md`. In short: sentences go to the model in batches. The model returns
corrected sentences, and a word diff finds the changed words. Guards reject changes to
negation, numbers, quotes and Markdown, and changes that rewrite too much. A suggestion that
overlaps one of Harper's own suggestions is dropped. The design is based on
[Margin](https://github.com/phoenixak/margin) (MIT).
