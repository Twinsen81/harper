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
scripts/install-llm-harper.sh --setup-model --enable-llm
```

The script:

1. Installs missing build tools (Rust, Node.js, pnpm, just, wasm-pack).
2. Builds Harper Desktop. The first build takes 10-20 minutes.
3. With `--setup-model`: installs LM Studio if necessary, downloads the recommended model,
   starts LM Studio's server and loads the model.
4. Quits Harper, replaces `/Applications/Harper.app` with this build and starts it.
   If the old app is signed with a developer Team ID (an official release is), the script
   first saves a copy at `~/Applications/Harper-official-backup.app`. It does this only
   once and never changes an existing copy. The old app also goes to a temporary folder.
5. With `--enable-llm`: turns on the AI check in Harper's settings.

Then:

1. Give Harper the Accessibility permission again: System Settings > Privacy & Security >
   Accessibility. You must do this after each install. This build has no developer
   signature, so macOS treats each new build as a different app. If the switch for Harper
   is already on, turn it off and on. Without the permission, Harper shows no highlights
   in other apps.
2. Open Harper's Settings > General > "AI check (prototype)" and click
   "Test the connection". You should see the corrected test sentence in about 1-5 seconds.

Options of the script: `--build-only`, `--with-harper-ls` (also installs the language
server for editors), `--help`.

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

## Settings in Harper

Settings > General > "AI check (prototype)":

- **Check with a local language model**: on or off.
- **Endpoint**: `http://localhost:1234/v1/chat/completions` (LM Studio's default). Any server
  with the OpenAI chat completions API works, for example Ollama or llama.cpp's
  `llama-server`. Harper was tested with LM Studio. Ollama was tested with the eval only
  (see "Evaluations").
- **Model**: the model name in LM Studio, for example `google/gemma-4-12b`. If it is set,
  LM Studio loads the model on the first request. If it is empty, Harper uses the model that
  LM Studio has loaded.
- **Wait after typing**: the AI check starts after this time without changes. 600 ms is good.

To turn off the AI check from a suggestion, use "Turn off AI check" in its popup.

## Update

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
  belongs to an older build. Turn Harper's switch off and on in System Settings.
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
   scripts/install-llm-harper.sh --setup-model --enable-llm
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
   Accessibility; if the switch is already on, turn it off and on), then type
   "Yesterday we go to the office" in an app that Harper checks, for example Notes or Slack,
   and wait about 2 seconds. "go" must get a suggestion with the
   label "AI".
6. Tell the user:
   - how to update (the "Update" section);
   - that this build does not update itself;
   - that they must give Harper the Accessibility permission again after each install;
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

## How it works

See `harper-llm/README.md`. In short: sentences go to the model in batches. The model returns
corrected sentences, and a word diff finds the changed words. Guards reject changes to
negation, numbers, quotes and Markdown, and changes that rewrite too much. A suggestion that
overlaps one of Harper's own suggestions is dropped. The design is based on
[Margin](https://github.com/phoenixak/margin) (MIT).
