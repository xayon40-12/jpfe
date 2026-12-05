#!/usr/bin/env bash
# Download the JMdict and KANJIDIC2 release pinned in jmdict.lock, check their SHA-256, and extract into target/jmdict/:
# - headwords.tsv: the headwords the tokenizer merges tokens into
# - definitions.tsv: the definitions of every word, for the viewer's reader
# - kanji.tsv: readings and meanings of every kanji, for the viewer's reader
#
#   scripts/fetch-jmdict.sh            fetch the pinned release (nothing to do when already extracted)
#   scripts/fetch-jmdict.sh --update   pin the latest release in jmdict.lock, then fetch it
#
# Releases come from https://github.com/scriptin/jmdict-simplified, which publishes JMdict and KANJIDIC2 (EDRDG,
# CC BY-SA 4.0) as JSON every week and keeps the older releases, so a version can be pinned.
# Needs curl, tar and python3. Building the CLI runs this when the headwords are missing.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
lock="$root/jmdict.lock"
out="$root/target/jmdict"
repo=scriptin/jmdict-simplified

sha256() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }
# url <version> <file prefix>
url() { echo "https://github.com/$repo/releases/download/${1//+/%2B}/$2-${1//+/%2B}.json.tgz"; }
lock_value() { sed -n "s/^$1=//p" "$lock"; }

mkdir -p "$out"
if [ "${1:-}" = "--update" ]; then
  previous=$(lock_value version 2>/dev/null || true)
  version=$(curl -fsSL "https://api.github.com/repos/$repo/releases/latest" | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["tag_name"])')
  for prefix in jmdict-eng kanjidic2-en; do
    [ -f "$out/$prefix-$version.json.tgz" ] || curl -fsSL -o "$out/$prefix-$version.json.tgz" "$(url "$version" "$prefix")"
  done
  cat > "$lock" <<EOF
# JMdict release used to merge tokens into dictionary words, and for the reader's definitions and kanji
# (see scripts/fetch-jmdict.sh)
version=$version
sha256=$(sha256 "$out/jmdict-eng-$version.json.tgz")
kanjidic_sha256=$(sha256 "$out/kanjidic2-en-$version.json.tgz")
kanjium_commit=$(lock_value kanjium_commit)
kanjium_sha256=$(lock_value kanjium_sha256)
kanjivg_version=$(lock_value kanjivg_version)
kanjivg_asset=$(lock_value kanjivg_asset)
kanjivg_sha256=$(lock_value kanjivg_sha256)
EOF
  echo "jmdict.lock: ${previous:-none} -> $version"
fi

version=$(lock_value version)
# Extracted files are only made again for another release, or when the script making them or jmdict.lock changed
up_to_date() { [ -f "$1" ] && [ "$(head -1 "$1")" = "# $2 $version" ] && [ "$1" -nt "$root/scripts/$3" ] && [ "$1" -nt "$lock" ]; }
if up_to_date "$out/headwords.tsv" JMdict jmdict-headwords.py && up_to_date "$out/definitions.tsv" JMdict jmdict-definitions.py \
  && up_to_date "$out/kanji.tsv" KANJIDIC2 kanjidic.py; then
  exit 0
fi

# fetch_file <filename> <url> <expected SHA-256> <cleanup glob>: path, downloaded and checked
fetch_file() {
  local dest="$out/$1"
  if [ ! -f "$dest" ] || [ "$(sha256 "$dest")" != "$3" ]; then
    echo "Downloading $1" >&2
    curl -fsSL -o "$dest.part" "$2"
    local actual
    actual=$(sha256 "$dest.part")
    if [ "$actual" != "$3" ]; then
      rm -f "$dest.part"
      echo "$1: SHA-256 is $actual, jmdict.lock expects $3" >&2
      exit 1
    fi
    mv "$dest.part" "$dest"
  fi
  find "$out" -name "$4" ! -name "$(basename "$dest")" -delete
  echo "$dest"
}
# extract <archive> <script> <output> [extra args...]
extract() {
  local archive="$1" script="$2" output="$3"
  shift 3
  tar -xzOf "$archive" | python3 -I "$root/scripts/$script" "$version" "$@" > "$out/$output.part"
  mv "$out/$output.part" "$out/$output"
}

kanjium_commit=$(lock_value kanjium_commit)
kanjivg_version=$(lock_value kanjivg_version)
kanjivg_asset=$(lock_value kanjivg_asset)

jmdict=$(fetch_file "jmdict-eng-$version.json.tgz" "$(url "$version" jmdict-eng)" "$(lock_value sha256)" "jmdict-eng-*.json.tgz")
kanjidic=$(fetch_file "kanjidic2-en-$version.json.tgz" "$(url "$version" kanjidic2-en)" "$(lock_value kanjidic_sha256)" "kanjidic2-en-*.json.tgz")
kanjium=$(fetch_file "accents-$kanjium_commit.txt" "https://raw.githubusercontent.com/mifunetoshiro/kanjium/$kanjium_commit/data/source_files/raw/accents.txt" "$(lock_value kanjium_sha256)" "accents-*.txt")
kanjivg=$(fetch_file "kanjivg-$kanjivg_version.zip" "https://github.com/KanjiVG/kanjivg/releases/download/$kanjivg_version/$kanjivg_asset" "$(lock_value kanjivg_sha256)" "kanjivg-*.zip")

extract "$jmdict" jmdict-headwords.py headwords.tsv
extract "$jmdict" jmdict-definitions.py definitions.tsv --accents "$kanjium"
extract "$kanjidic" kanjidic.py kanji.tsv --kanjivg "$kanjivg"
