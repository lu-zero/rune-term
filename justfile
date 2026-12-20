# Common development tasks for rune-term.

default:
    @just --list

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

# The workspace with default features (rune-term spawns shells), then rune-term without them.
clippy:
    cargo clippy --workspace --all-targets -- -D warnings
    cargo clippy -p rune-term --all-targets --no-default-features --features graphics -- -D warnings

check:
    cargo check --workspace --all-targets
    cargo check -p rune-term --all-targets --no-default-features --features graphics

check-lib:
    cargo check -p rune-term --no-default-features --lib
    cargo check -p term-control -p rune-term-ctl

# rune-term's tests differ by feature: the shell link with `pty`, the window without it.
test-lib:
    cargo build -p rune-term-keeper
    cargo test --workspace --lib
    cargo test -p rune-term --no-default-features --lib

test-grid:
    cargo test -p rune-term --test grid_pipeline

test-headless:
    RUNE_TERM_DISABLE_IPC=1 RUNE_TERM_NO_GEOMETRY=1 cargo test -p rune-term --no-default-features --features font-bundled --test headless

test: test-lib

# Headless snapshot of the OSC notification toasts.
test-notify:
    ./scripts/notify.sh

# Pre-commit gate: formatting, clippy (no warnings), and lib tests.
check-all: fmt-check clippy test-lib

# Launch the bundle's binary in the foreground, so macOS shows the app's
# own icon; a bare binary gets the generic exec tile.
run-app profile: (bundle profile)
    ./target/{{ replace(profile, "dev", "debug") }}/rune-term.app/Contents/MacOS/rune-term

run: (run-app "dev")

# Release build, keeper included: the app hands its local shells to the
# keeper at exit.
run-release: (run-app "release")

# Build, hand every running instance's local shells to the keeper, quit them
# all, then relaunch once and adopt them. Any live instance can hold the setup
# to reload, not just the one with the well-known socket.
rerun: bundle
    #!/usr/bin/env bash
    set -euo pipefail
    ctl=./target/release/rune-term-ctl
    dir="${TMPDIR:-/tmp}/rune-term"
    sockets=()
    for sock in "$dir"/control.sock "$dir"/control-*.sock; do
        [ -S "$sock" ] || continue
        if $ctl --socket "$sock" ping >/dev/null 2>&1; then
            sockets+=("$sock")
        fi
    done
    if [ ${#sockets[@]} -eq 0 ]; then
        keepers="${XDG_STATE_HOME:-$HOME/.local/state}/rune-term/keepers"
        mkdir -p "$keepers"
        touch "$keepers/handover.on"
    else
        for sock in "${sockets[@]}"; do
            $ctl --socket "$sock" handover >/dev/null 2>&1 || true
        done
        for sock in "${sockets[@]}"; do
            $ctl --socket "$sock" quit >/dev/null 2>&1 || true
        done
    fi
    # Wait until no instance answers: `ping` fails once its socket stops
    # answering (each instance removes its sockets last at exit). Handing
    # shells to keepers takes a moment, so allow 30 s — and if one still
    # answers after that, do not start another next to it.
    for _ in $(seq 1 300); do
        any=0
        for sock in "$dir"/control.sock "$dir"/control-*.sock; do
            [ -S "$sock" ] || continue
            if $ctl --socket "$sock" ping >/dev/null 2>&1; then
                any=1
            fi
        done
        [ "$any" -eq 0 ] && break
        sleep 0.1
    done
    for sock in "$dir"/control.sock "$dir"/control-*.sock; do
        [ -S "$sock" ] || continue
        if $ctl --socket "$sock" ping >/dev/null 2>&1; then
            echo "rune-term still answers on $sock after 30 s; not relaunching" >&2
            exit 1
        fi
    done
    log="${TMPDIR:-/tmp}/rune-term-rerun.log"
    # Launch through the bundle so macOS shows the app's own icon; a bare
    # binary gets the generic exec tile.
    nohup "$PWD/target/release/rune-term.app/Contents/MacOS/rune-term" >"$log" 2>&1 &
    echo "rune-term relaunched; log: $log"

# Headless pictures of the settings and the terminal features. Settings have light and dark captures; the terminal shots use the dark theme from term-config.
shots:
    #!/usr/bin/env bash
    set -euo pipefail
    root="$(pwd)"
    cargo build -p rune-term --no-default-features --features font-bundled,font-fallback-common --offline
    mkdir -p "$root/docs/images"
    bin="$root/target/debug/rune-term"
    settings() {
        local name="$1" script="$2" mode="$3" home config=config
        if [ "$mode" = dark ]; then config=config-dark; fi
        home="$(mktemp -d)"
        cp -R "$root/docs/shots/$config/rune-term" "$home/rune-term"
        RUNE_TERM_DISABLE_IPC=1 RUNE_TERM_NO_GEOMETRY=1 XDG_CONFIG_HOME="$home" "$bin" --rune-args \
            --theme "$mode" \
            --window settings --size 880x560 --scale 2 \
            --script "$root/docs/shots/$script" \
            --snap "$root/docs/images/$name.png"
        rm -rf "$home"
    }
    settings settings-general settle.json light
    settings settings-profiles profiles.json light
    settings settings-theme-menu theme-menu.json light
    settings settings-hosts hosts.json light
    settings settings-themes themes.json light
    settings settings-color color.json light
    settings settings-general-dark settle.json dark
    settings settings-profiles-dark profiles.json dark
    settings settings-theme-menu-dark theme-menu.json dark
    settings settings-hosts-dark hosts.json dark
    settings settings-themes-dark themes.json dark
    settings settings-color-dark color.json dark
    # 960×560 at scale 2, Maple Mono NF 14pt. The pane is 106×30 cells.
    term() {
        local name="$1" source="$2" script="$3" home
        home="$(mktemp -d)"
        cp -R "$root/docs/shots/term-config/rune-term" "$home/rune-term"
        case "$source" in
            truecolor) python3 "$root/docs/shots/truecolor.py" 106 30 > "$home/inject.bin" ;;
            *.txt)
                python3 -c 'import sys; sys.stdout.buffer.write(open(sys.argv[1], "rb").read().replace(b"\n", b"\r\n"))' \
                    "$root/docs/shots/$source" > "$home/inject.bin"
                ;;
            *) python3 "$root/docs/shots/features.py" "$source" 30 > "$home/inject.bin" ;;
        esac
        XDG_CONFIG_HOME="$home" RUNE_TERM_INJECT="$home/inject.bin" "$bin" --rune-args \
            --size 960x560 --scale 2 \
            --script "$root/docs/shots/$script" \
            --snap "$root/docs/images/$name.png"
        rm -rf "$home"
    }
    term terminal-tabs truecolor tabs.json
    term terminal-split truecolor split.json
    term terminal-search truecolor search.json
    term terminal-selection text selection.json
    term terminal-link link link.json
    term terminal-links links links.json
    term terminal-links-plain links links-plain.json
    term terminal-scrollback scroll scrollback.json
    term terminal-multilingual multilingual.txt settle.json

# The mdBook site, from README.md and docs/ staged into target/site-src by site/stage.py.
site:
    python3 site/stage.py
    mdbook build site

# Preview the staged copy on port 3000; edits under docs/ need a re-run.
site-serve host="localhost":
    python3 site/stage.py
    mdbook serve site --hostname {{host}}

# Regenerate the CLI man pages and Markdown reference from the derive spec.
docs-cli:
    WINNOW_ARGS_SPEC="$(pwd)/target/spec" cargo check -p rune-term-ctl
    cargo run -p rune-term-ctl --example generate-docs

ci: check-all

# Build the app, keeper and control CLI into ~/.local/bin.
install:
    cargo build --release -p rune-term -p rune-term-keeper -p rune-term-ctl
    install -d "$HOME/.local/bin"
    install -m 755 target/release/rune-term target/release/rune-term-keeper target/release/rune-term-ctl "$HOME/.local/bin/"

# Regenerate the app icon PNG, .icns and preview from rune-term/assets/rune-term.svg.
icons:
    #!/usr/bin/env bash
    set -euo pipefail
    svg=rune-term/assets/rune-term.svg
    setdir="${TMPDIR:-/tmp}/rune-term.iconset"
    rm -rf "$setdir"
    mkdir -p "$setdir"
    for size in 16 32 64 128 256 512 1024; do
        rsvg-convert -w "$size" -h "$size" "$svg" -o "$setdir/icon_${size}x${size}.png"
    done
    rsvg-convert -w 32 -h 32 "$svg" -o "$setdir/icon_16x16@2x.png"
    rsvg-convert -w 128 -h 128 "$svg" -o "$setdir/icon_64x64@2x.png"
    rsvg-convert -w 512 -h 512 "$svg" -o "$setdir/icon_256x256@2x.png"
    rsvg-convert -w 1024 -h 1024 "$svg" -o "$setdir/icon_512x512@2x.png"
    iconutil -c icns "$setdir" -o rune-term/assets/rune-term.icns
    cp "$setdir/icon_512x512@2x.png" rune-term/assets/rune-term.png
    cp rune-term/assets/rune-term.png docs/images/app-icon.png

# A macOS app bundle with an identifier, so Rune can post system notifications.
bundle profile="release":
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --profile {{profile}} -p rune-term -p rune-term-keeper -p rune-term-ctl
    dir=target/{{ replace(profile, "dev", "debug") }}
    app="$dir/rune-term.app"
    rm -rf "$app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp rune-term/assets/macos/rune-term.app/Contents/Info.plist "$app/Contents/Info.plist"
    cp rune-term/assets/rune-term.icns "$app/Contents/Resources/rune-term.icns"
    install -m 755 "$dir/rune-term" "$dir/rune-term-keeper" "$dir/rune-term-ctl" "$app/Contents/MacOS/"
    # The linker's own signature is not enough for macOS to register the app
    # for notifications; an explicit ad-hoc one gives it a stable identity.
    codesign --force --sign - "$app"
    echo "$app"

# The prompt marks as files to source, for every shell.
install-shell-integration dir: (install-shell-integration-bash dir) (install-shell-integration-zsh dir)

# rune-term.sh, for a profile directory such as /etc/profile.d.
install-shell-integration-bash dir:
    install -d "{{dir}}"
    install -m 644 rune-term/assets/shell/rune-term.bash "{{dir}}/rune-term.sh"

# rune-term.zsh, to source from a zshrc.
install-shell-integration-zsh dir:
    install -d "{{dir}}"
    install -m 644 rune-term/assets/shell/rune-term.zsh "{{dir}}/rune-term.zsh"

ctl *args:
    cargo run -p rune-term-ctl -- {{args}}

# rune-term-agent into ~/.local/bin, where rune-term looks for it over ssh.
agent-install:
    cargo install --force --path rune-term-agent --root "$HOME/.local"

