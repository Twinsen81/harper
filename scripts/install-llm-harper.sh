#!/usr/bin/env bash
# Builds Harper Desktop with the local LLM check (branch llm-prototype) and installs it.
# See LLM_FORK.md. Run it from anywhere inside the repository.
#
# Usage: scripts/install-llm-harper.sh [options]
#   --build-only       Build the app, but do not install it.
#   --with-harper-ls   Also install the harper-ls language server (cargo install).
#   --setup-model      Also install LM Studio (if missing), download the recommended model,
#                      load it, and start the LM Studio server.
#   --enable-llm       Turn on the AI check in Harper's settings and set the model name.
#                      Needs --setup-model, or a model name in HARPER_LLM_MODEL.
#   --setup-signing    Create a local code-signing certificate in the login keychain, if it
#                      is missing. Every later build is signed with it, so macOS keeps the
#                      Accessibility permission after an update. Name of the certificate:
#                      "Harper Local Signing", or the value of HARPER_SIGNING_IDENTITY.
#   -h, --help         Show this help.
set -euo pipefail

build_only=false
with_harper_ls=false
setup_model=false
enable_llm=false
setup_signing=false

for arg in "$@"; do
  case "$arg" in
    --build-only) build_only=true ;;
    --with-harper-ls) with_harper_ls=true ;;
    --setup-model) setup_model=true ;;
    --enable-llm) enable_llm=true ;;
    --setup-signing) setup_signing=true ;;
    -h | --help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "Unknown option: $arg" >&2; exit 2 ;;
  esac
done

step() { printf '\n==> %s\n' "$*"; }
fail() { printf '\nError: %s\n' "$*" >&2; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

# An ad-hoc signature identifies the app only by a hash of its binary, so macOS treats each
# build as a new app and drops the Accessibility permission. A certificate gives a stable
# identity: the app ID plus the certificate.
signing_identity="${HARPER_SIGNING_IDENTITY:-Harper Local Signing}"
keychain="$HOME/Library/Keychains/login.keychain-db"

has_signing_identity() {
  security find-identity -p codesigning "$keychain" 2>/dev/null | grep -qF "\"$signing_identity\""
}

# Self-signed, valid for 10 years. The private key stays in the login keychain, and only
# codesign may use it. The certificate is not trusted for anything else.
create_signing_identity() {
  local dir pass
  dir="$(umask 077 && mktemp -d)"
  pass="$(/usr/bin/openssl rand -hex 16)"
  cat >"$dir/cert.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $signing_identity
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
EOF
  # macOS's LibreSSL writes a PKCS#12 file that `security import` can read.
  /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$dir/cert.cnf" \
    -keyout "$dir/key.pem" -out "$dir/cert.pem" 2>/dev/null
  # The keychain names the key after the file, and shows that name when it asks for access.
  /usr/bin/openssl pkcs12 -export -inkey "$dir/key.pem" -in "$dir/cert.pem" \
    -name "$signing_identity" -out "$dir/$signing_identity.p12" -passout "pass:$pass"
  security import "$dir/$signing_identity.p12" -k "$keychain" -P "$pass" -T /usr/bin/codesign >/dev/null
  rm -rf "$dir"
}

if $enable_llm && ! $setup_model && [[ -z "${HARPER_LLM_MODEL:-}" ]]; then
  fail "--enable-llm needs --setup-model or HARPER_LLM_MODEL."
fi

repo="$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
cd "$repo"

[[ "$(uname -s)" == "Darwin" ]] || fail "This script supports macOS only."
[[ "$(uname -m)" == "arm64" ]] || fail "This script supports Apple Silicon Macs only."

ram_gb=$(( $(sysctl -n hw.memsize) / 1024 / 1024 / 1024 ))
if (( ram_gb >= 32 )); then
  model_url="https://huggingface.co/lmstudio-community/gemma-4-12B-it-MLX-6bit"
  model_key="google/gemma-4-12b"
  model_note="Gemma 4 12B, MLX 6-bit (9.8 GB)"
else
  model_url="https://huggingface.co/lmstudio-community/gemma-4-12B-it-QAT-GGUF"
  model_key="google/gemma-4-12b-qat"
  model_note="Gemma 4 12B QAT, GGUF (7.2 GB)"
fi
(( ram_gb >= 24 )) || echo "Warning: this Mac has ${ram_gb} GB of RAM. The AI check needs about 24 GB or more."

step "Checking the build tools"
xcode-select -p >/dev/null 2>&1 || fail "Install the Xcode Command Line Tools first: xcode-select --install"
has brew || fail "Install Homebrew first: https://brew.sh"

if $setup_signing; then
  step "Checking the signing certificate"
  if has_signing_identity; then
    echo "\"$signing_identity\" already exists."
  else
    create_signing_identity
    has_signing_identity || fail "Could not create the signing certificate \"$signing_identity\"."
    echo "Created \"$signing_identity\" in the login keychain."
    echo "At the first signing, macOS asks whether codesign may use this key. The build waits"
    echo "for the answer: enter your login password and click \"Always Allow\". It does not ask again."
  fi
fi

if ! has cargo; then
  [[ -x "$HOME/.cargo/bin/cargo" ]] || {
    echo "Installing Rust (rustup)..."
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path
  }
  export PATH="$HOME/.cargo/bin:$PATH"
fi
rustup target list --installed | grep -q '^wasm32-unknown-unknown$' || rustup target add wasm32-unknown-unknown

if ! has node; then
  echo "Installing Node.js..."
  brew install node
fi
node_major=$(node -p 'process.versions.node.split(".")[0]')
(( node_major >= 22 )) || fail "Node.js 22 or newer is required (found $(node -v))."

if ! has pnpm; then
  echo "Installing pnpm..."
  corepack enable 2>/dev/null || brew install pnpm
fi

for tool in just wasm-pack; do
  has "$tool" || { echo "Installing $tool..."; brew install "$tool"; }
done

step "Building the web packages (harper.js, editor, components)"
just build-harperjs build-lint-framework build-components build-harper-editor

step "Building Harper Desktop (takes 10-20 minutes the first time)"
(
  cd harper-desktop
  pnpm install
  # No updater files: they need the official signing key, and this build never updates itself.
  # Sign the whole bundle ad hoc ("-"). Without it, only the binary has the linker signature,
  # the bundle does not pass codesign --verify, and macOS may not keep the Accessibility grant.
  pnpm tauri build -b app \
    --config '{"bundle":{"createUpdaterArtifacts":false,"macOS":{"signingIdentity":"-"}}}' \
    --target aarch64-apple-darwin
)
app="$repo/harper-desktop/src-tauri/target/aarch64-apple-darwin/release/bundle/macos/Harper.app"
[[ -d "$app" ]] || fail "The build finished, but $app does not exist."
"$app/Contents/MacOS/harper-desktop" check-bundle >/dev/null || fail "The app has no usable production web UI. Nothing was installed."
if has_signing_identity; then
  codesign --force --deep --sign "$signing_identity" "$app"
  echo "Signed with \"$signing_identity\". macOS keeps the Accessibility permission after updates."
else
  echo "Signed ad hoc. Run the script once with --setup-signing, so that macOS keeps the"
  echo "Accessibility permission after updates."
fi
codesign --verify --deep --strict "$app" || fail "The signature of $app is not valid."
echo "Built: $app"

if $with_harper_ls; then
  step "Installing harper-ls"
  cargo install --locked --path harper-ls
fi

if $setup_model; then
  step "Setting up LM Studio and the model: $model_note"
  lms="$HOME/.lmstudio/bin/lms"
  if [[ ! -x "$lms" ]]; then
    [[ -d "/Applications/LM Studio.app" ]] || brew install --cask lm-studio
    echo "Starting LM Studio once, so that it installs its command-line tool..."
    open -a "LM Studio"
    for _ in $(seq 1 60); do [[ -x "$lms" ]] && break; sleep 2; done
    [[ -x "$lms" ]] || fail "LM Studio did not install $lms. Open LM Studio once, then run this script again."
  fi
  "$lms" get "$model_url" --yes
  "$lms" server start
  "$lms" load "$model_key" --context-length 8192 --yes || echo "Could not load $model_key now. LM Studio loads it on the first request."
fi

if $build_only; then
  step "Done (build only). The app is at: $app"
  exit 0
fi

step "Installing to /Applications"
osascript -e 'quit app "Harper"' >/dev/null 2>&1 || true
for _ in $(seq 1 20); do pgrep -f "Harper.app/Contents/MacOS/harper-desktop" >/dev/null || break; sleep 0.5; done
pkill -f "Harper.app/Contents/MacOS/harper-desktop" 2>/dev/null || true

official_backup="$HOME/Applications/Harper-official-backup.app"
if [[ -d /Applications/Harper.app ]]; then
  # An official release is signed with a Team ID. This build has none (ad-hoc signature).
  # Keep one copy of the official app, so that the user can go back to it (see LLM_FORK.md).
  team_id="$({ codesign -dv /Applications/Harper.app 2>&1 || true; } | sed -n 's/^TeamIdentifier=//p')"
  if [[ -n "$team_id" && "$team_id" != "not set" && ! -e "$official_backup" ]]; then
    mkdir -p "$HOME/Applications"
    ditto /Applications/Harper.app "$official_backup"
    echo "The official Harper.app is saved at $official_backup."
  fi
  backup="$(mktemp -d)/Harper.app"
  mv /Applications/Harper.app "$backup"
  echo "The previous Harper.app is at $backup (deleted when macOS cleans temporary files)."
fi
cp -R "$app" /Applications/Harper.app

model="${HARPER_LLM_MODEL:-}"
$setup_model && model="$model_key"
[[ -n "$model" ]] || model="$model_key"

if $enable_llm; then
  step "Turning on the AI check"
  config="$HOME/Library/Application Support/harper-desktop/config.json"
  if [[ -f "$config" ]]; then
    python3 -I - "$config" "$model" <<'PY'
import json, sys
path, model = sys.argv[1], sys.argv[2]
with open(path) as file:
    config = json.load(file)
llm = config.setdefault("llm", {})
llm.update({"enabled": True, "model": model, "idleMs": 600, "completeSentencesOnly": False})
with open(path, "w") as file:
    json.dump(config, file)
print(f"AI check on, model {model}.")
PY
  else
    echo "No Harper settings yet. Open Harper once, finish the setup, then run: scripts/install-llm-harper.sh --enable-llm"
  fi
fi

open /Applications/Harper.app

step "Done"
cat <<EOF
Next steps:
  1. If macOS asks, give Harper the Accessibility permission
     (System Settings > Privacy & Security > Accessibility). With the signing certificate
     (--setup-signing) you do this once. Without it, after each install: remove Harper
     from the list and add it again.
  2. Harper > Settings > General > "AI check (prototype)": turn it on, set the model to
     "$model", and click "Test the connection".
  3. Keep LM Studio running with its server started (LM Studio > Developer).
To update later: git pull, then run this script again.
EOF
