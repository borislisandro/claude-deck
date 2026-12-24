#!/usr/bin/env bash
# Install claude-deck for the current user (no root needed).
#
#   packaging/install.sh                 build, install the binary, widget, icon, launcher, shortcuts,
#                                        and start it in the background at login (ready on the panel
#                                        and for Meta+Space, without opening the deck)
#   packaging/install.sh --add-to-panel  also put the island on your top panel, left of the
#                                        first system monitor widget, as its own island
#   packaging/install.sh --voice         also set up voice prompts (Meta+Space): offline
#                                        speech to text, about 1 GB in ~/.local/share
#   packaging/install.sh --no-autostart  don't start it at login (it then starts with Meta+C)
#   packaging/install.sh --uninstall     remove it again (asks before closing an open deck;
#                                        says what it leaves)
set -euo pipefail

ADD_TO_PANEL=0; VOICE=0; UNINSTALL=0; AUTOSTART=1
for arg in "$@"; do
    case "$arg" in
        --add-to-panel) ADD_TO_PANEL=1 ;;
        --voice) VOICE=1 ;;
        --no-autostart) AUTOSTART=0 ;;
        --uninstall) UNINSTALL=1 ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done

cd "$(dirname "$0")/.."
BIN_DIR="$HOME/.local/bin"
BIN="$BIN_DIR/claude-deck"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
APPS="$DATA/applications"
WIDGET_ID="com.borislisandro.claudedeck"

say() { printf '\033[1;38;2;217;119;87m✻\033[0m %s\n' "$*"; }

kglobalaccel() { # method args...
    gdbus call --session --dest org.kde.kglobalaccel --object-path /kglobalaccel \
        --method "org.kde.KGlobalAccel.$1" "${@:2}" 2>/dev/null
}

if (( UNINSTALL )); then
    if [[ -n "${CLAUDE_DECK_SID:-}" ]]; then
        echo "This terminal is in the deck, which uninstalling closes. Run it from another one." >&2
        exit 1
    fi
    # Closing the deck ends every Claude session and whatever runs in its panes.
    if "$BIN" ls >/dev/null 2>&1 && "$BIN" watch --once 2>/dev/null | grep -q '"running": *true'; then
        "$BIN" ls || true
        if [[ ! -t 0 ]]; then
            echo "The deck is open. Close it first: claude-deck quit" >&2
            exit 1
        fi
        read -rp "Uninstalling closes the deck and every session above. Go on? [y/N] " yes
        [[ "$yes" == [yY]* ]] || { say "Nothing was changed."; exit 1; }
    fi
    "$BIN" stop 2>/dev/null || true
    "$BIN" autostart off >/dev/null 2>&1 || rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/claude-deck.desktop"
    kpackagetool6 -t Plasma/Applet -r "$WIDGET_ID" 2>/dev/null || true
    kglobalaccel unregister claude-deck.desktop _launch >/dev/null || true
    kglobalaccel unregister claude-deck.desktop NextWaiting >/dev/null || true
    kglobalaccel unregister claude-deck-voice.desktop _launch >/dev/null || true
    rm -f "$BIN" "$APPS/claude-deck.desktop" "$DATA/kglobalaccel/claude-deck.desktop" \
          "$APPS/claude-deck-voice.desktop" "$DATA/kglobalaccel/claude-deck-voice.desktop" \
          "$DATA/icons/hicolor/scalable/apps/claudedeck.svg" "$DATA/icons/hicolor/scalable/apps/claude-deck.svg"
    rm -rf "$DATA/claude-deck"
    say "Uninstalled. Still here, to delete yourself if you want:"
    say "  ${XDG_STATE_HOME:-$HOME/.local/state}/claude-deck   saved workspaces, usage, logs"
    say "  ${XDG_CONFIG_HOME:-$HOME/.config}/claude-deck   your settings"
    say "  ~/.cache/huggingface/hub/models--*whisper*   the speech model, if you set up voice"
    say "  the island on your panel, if you added it: right-click it, Remove"
    exit 0
fi

for tool in kitty cargo kpackagetool6 gdbus; do
    command -v "$tool" >/dev/null || { echo "missing: $tool" >&2; exit 1; }
done

say "Building (release)…"
# Here, wherever your cargo usually builds: this is where it is installed from.
CARGO_TARGET_DIR="$PWD/target" nice -n 19 ionice -c3 cargo build --release --locked --quiet

say "Installing the binary to $BIN"
install -Dm755 target/release/claude-deck "$BIN"
# A running deck keeps its sessions; the daemon is swapped underneath it.
UPGRADED=1
"$BIN" upgrade 2>&1 | sed 's/^/  /' || UPGRADED=0
if (( AUTOSTART )); then
    say "Starting in the background, now and at every login"
    "$BIN" autostart on >/dev/null
else
    "$BIN" autostart off >/dev/null
fi

say "Installing the panel widget"
WIDGET_CHANGED=0
if kpackagetool6 -t Plasma/Applet -s "$WIDGET_ID" >/dev/null 2>&1; then
    diff -rq plasmoid/package "$DATA/plasma/plasmoids/$WIDGET_ID" >/dev/null 2>&1 || WIDGET_CHANGED=1
    kpackagetool6 -t Plasma/Applet -u plasmoid/package >/dev/null
else
    kpackagetool6 -t Plasma/Applet -i plasmoid/package >/dev/null
fi

# The icon name has no dash on purpose: KDE trims "claude-deck" to "claude" when a theme lacks it,
# which picks up a theme's Anthropic logo instead of ours.
say "Installing the launcher and global shortcuts (Meta+C, Meta+Shift+C, Meta+Space)"
install -Dm644 packaging/claude-deck.svg "$DATA/icons/hicolor/scalable/apps/claudedeck.svg"
mkdir -p "$APPS" "$DATA/kglobalaccel"
for f in claude-deck claude-deck-voice; do
    sed "s|@BIN@|$BIN|g" "packaging/$f.desktop" > "$APPS/$f.desktop"
    ln -sf "$APPS/$f.desktop" "$DATA/kglobalaccel/$f.desktop"
done
kbuildsycoca6 >/dev/null 2>&1 || true
# kglobalaccel reads launcher shortcuts at login; register them now too, the way
# System Settings does, so they work without logging out.
register_shortcut() { # action-id friendly-name qt-key-code [launcher] [component]
    local launcher="${4:-claude-deck.desktop}" component="${5:-Claude Deck}"
    local id="['$launcher', '$1', '$component', '$2']"
    kglobalaccel doRegister "$id" >/dev/null || return 0
    # The default (flag 8), then the key itself (2) without the flag that overrides (4):
    # a key you chose in System Settings stays.
    kglobalaccel setShortcutKeys "$id" "[([$3],)]" 8 >/dev/null || true
    kglobalaccel setShortcutKeys "$id" "[([$3],)]" 2 >/dev/null || true
}
META=$((0x10000000)); SHIFT=$((0x02000000)); KEY_C=$((0x43)); KEY_SPACE=$((0x20))
register_shortcut _launch "Claude Deck" $((META + KEY_C))
register_shortcut NextWaiting "Jump to the Session Waiting Longest" $((META + SHIFT + KEY_C))
# An earlier install put the voice shortcut on the main launcher, where KWin never
# found it: free Meta+Space there first.
kglobalaccel unregister claude-deck.desktop Voice >/dev/null || true
register_shortcut _launch "Talk to Claude" $((META + KEY_SPACE)) claude-deck-voice.desktop "Talk to Claude"

if (( ADD_TO_PANEL )); then
    say "Adding the island to the top panel"
    script=$(cat <<'JS'
const id = "com.borislisandro.claudedeck";
let done = false;
for (const p of panels()) {
    if (done || p.location !== "top") continue;
    if (p.widgets(id).length > 0) { print("already on the panel"); done = true; break; }
    // Insert just left of the first system monitor (the CPU/GPU temperatures).
    const anchor = p.widgets("org.kde.plasma.systemmonitor")[0];
    let w;
    if (anchor) {
        const g = anchor.geometry;
        w = p.addWidget(id, g.x + 1, g.y + g.height / 2, 1, 1);
    } else {
        w = p.addWidget(id);
    }
    w.globalShortcut = "Meta+Alt+C";
    if (anchor) {
        // Panel Colorizer starts a new island at each spacer: keep the Claude island
        // separate from the system monitors with a small fixed spacer.
        const g = anchor.geometry;
        const s = p.addWidget("org.kde.plasma.panelspacer", g.x + 1, g.y + g.height / 2, 1, 1);
        s.currentConfigGroup = ["General"];
        s.writeConfig("expanding", false);
        s.writeConfig("length", 8);
    }
    if (p.widgets("luisbocanegra.panel.colorizer").length > 0) {
        // Colorizer draws the island; don't draw a second pill inside it.
        w.currentConfigGroup = ["General"];
        w.writeConfig("ownBackground", false);
    }
    done = true;
    print("added");
}
if (!done) print("no top panel found");
JS
)
    gdbus call --session --dest org.kde.plasmashell --object-path /PlasmaShell \
        --method org.kde.PlasmaShell.evaluateScript "$script" >/dev/null
fi

if (( VOICE )); then
    say "Setting up voice prompts (offline speech to text)"
    "$BIN" voice setup 2>&1 | sed 's/^/  /' || say "Voice setup failed. Everything else is installed; try again with: claude-deck voice setup"
fi

# Ready on the panel now, without opening the deck (after voice setup, so the
# speech model it keeps loaded is the one just installed).
if (( AUTOSTART && UPGRADED )); then
    "$BIN" start || true
fi

if (( ! UPGRADED )); then
    say "Installed, but the running deck could not be handed to the new version (see above)."
    say "Its sessions are still open. Run: claude-deck upgrade"
    exit 1
fi
if (( WIDGET_CHANGED )); then
    say "The panel widget changed: the panel shows the old one until you log out and in, or run"
    say "  systemctl --user restart plasma-plasmashell"
fi
say "Done. Click the critter on the panel or press Meta+C (or run: claude-deck) to open the deck."
if [[ -x "$DATA/claude-deck/voice/env/bin/python" ]]; then
    say "Press Meta+Space anywhere and talk to start a session."
else
    say "For voice prompts (Meta+Space): packaging/install.sh --voice, or claude-deck voice setup"
fi
case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) say "Note: $BIN_DIR is not on your PATH." ;;
esac
