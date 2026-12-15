#!/usr/bin/env bash
# Installe Argos sur ce Mac avec une signature stable.
#
# macOS rattache les autorisations (dossiers, micro, accès complet au disque) à la
# signature du programme. Une signature ad hoc change à chaque build : tout est alors à
# redonner. Signés avec le même certificat et le même identifiant, les builds successifs
# restent le même programme aux yeux de macOS.
#
#   scripts/macos/installer-local.sh                 # construit, signe, installe, relance
#   scripts/macos/installer-local.sh daemon          # le daemon seul (ou : app)
#   scripts/macos/installer-local.sh --resigner      # signe ce qui est déjà installé
#
# ARGOS_SIGN_IDENTITY choisit le certificat (défaut : « Alfred Dev »).
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
identity="${ARGOS_SIGN_IDENTITY:-Alfred Dev}"
support="$HOME/Library/Application Support/Argos"
daemon="$support/bin/argos-daemon"
app="/Applications/Argos.app"
label="argos-hub"
resign=false
parts=()

for arg in "$@"; do
  case $arg in
    --resigner) resign=true ;;
    app|daemon) parts+=("$arg") ;;
    *) echo "Argument inconnu : $arg" >&2; exit 2 ;;
  esac
done
[[ ${#parts[@]} -gt 0 ]] || parts=(app daemon)

# Sans certificat, on s'arrête : une installation ad hoc ferait perdre les autorisations.
if ! security find-identity -v -p codesigning | grep -qF "\"$identity\""; then
  echo "Certificat de signature « $identity » introuvable dans le Trousseau." >&2
  exit 1
fi

wants() { [[ " ${parts[*]} " == *" $1 "* ]]; }
stamp="$(date +%Y%m%d-%H%M%S)"
backup="$support/backups/installation-$stamp"
mkdir -p "$backup"

# Tout est construit et signé avant de toucher à ce qui est installé.
if wants daemon; then
  source="$daemon"
  if ! $resign; then
    (cd "$root" && cargo build --locked --release -p argos-daemon)
    source="$root/target/release/argos-daemon"
  fi
  rm -f "$daemon.new"
  cp "$source" "$daemon.new"
  codesign --force --sign "$identity" --identifier dev.argos.daemon "$daemon.new"
  codesign --verify --strict "$daemon.new"
fi
if wants app; then
  source="$app"
  if ! $resign; then
    # Jamais `cargo build -p argos-gui` seul : la fenêtre resterait blanche.
    (cd "$root/apps/gui" && npm run tauri build -- --bundles app)
    source="$root/target/release/bundle/macos/Argos.app"
  fi
  fresh="/Applications/.Argos.app.new"
  rm -rf "$fresh"
  ditto "$source" "$fresh"
  codesign --force --sign "$identity" --identifier dev.argos.gui --options runtime \
    --entitlements "$root/apps/gui/src-tauri/Entitlements.plist" "$fresh"
  codesign --verify --strict "$fresh"
fi

if wants app; then
  running=false
  if pkill -TERM -x argos-gui; then
    running=true
    for _ in {1..50}; do pgrep -x argos-gui >/dev/null || break; sleep 0.2; done
  fi
  [[ ! -d $app ]] || mv "$app" "$backup/Argos.app"
  mv "$fresh" "$app"
  ! $running || open "$app"
  echo "App installée : $app"
fi
if wants daemon; then
  [[ ! -f $daemon ]] || cp -p "$daemon" "$backup/argos-daemon"
  mv -f "$daemon.new" "$daemon"
  launchctl kickstart -k "gui/$(id -u)/$label"
  echo "Daemon installé et relancé : $daemon"
fi
echo "Versions précédentes : $backup"
