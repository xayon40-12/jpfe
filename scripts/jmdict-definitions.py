#!/usr/bin/env python3
"""Read a jmdict-simplified JSON release on stdin and print the definitions the viewer's reader shows, as TSV.

Lines, after the first one ("# JMdict <version>"):
- "#tags", then for each part-of-speech or usage tag: "<code>=<description>", tab-separated
- one line per entry, numbered from 0: spellings (・-separated), readings (・-separated), each followed by "*" when
  it is a common word (JMdict's priority tags) and optionally "@p1,p2,..." for Kanjium pitch accent downstep positions,
  then one field per sense: "<tags, comma-separated>|<glosses, separated by "; ">"
- "#index"
- one line per spelling or reading, sorted by it: the word, then its entries (comma-separated, the entries where
  it is a common word first)

Usage: tar -xzOf jmdict-eng-<version>.json.tgz | jmdict-definitions.py <version> [--accents accents.txt] > definitions.tsv
"""
import argparse
import json
import re
import sys

SEARCH_ONLY = {"sK", "sk"}
MIN_ENTRIES = 150_000  # a release with far fewer is broken
MIN_ACCENT_MATCHES = 40_000
COMBINING_KANA = set("ゃゅょぁぃぅぇぉゎャュョァィゥェォヮヵヶ")


def clean(text):
    """No tabs or line breaks, which separate the fields."""
    return " ".join(text.split())


def to_hiragana(text):
    """Normalize katakana (including iteration marks) to hiragana for accent matching."""
    out = []
    for ch in text:
        code = ord(ch)
        if 0x30A1 <= code <= 0x30F6 or 0x30FD <= code <= 0x30FE:
            out.append(chr(code - 0x60))
        else:
            out.append(ch)
    return "".join(out)


def mora_count(reading):
    """Count morae in a kana reading (small combining kana attach to the preceding mora)."""
    count = 0
    for i, ch in enumerate(reading):
        if i == 0 or ch not in COMBINING_KANA:
            count += 1
    return count


def load_accents(path):
    """Load Kanjium accents.txt into (by_pair, by_kana) lookup dicts."""
    by_pair = {}
    by_kana = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\r\n")
            if not line:
                continue
            cols = line.split("\t")
            if len(cols) < 3:
                continue
            headword, reading, raw_pitches = cols[0].strip(), cols[1].strip(), cols[2].strip()
            pitches = []
            for part in raw_pitches.split(","):
                part = re.sub(r"^\([^)]*\)", "", part.strip()).strip()
                if part.isdigit():
                    p = int(part)
                    if p not in pitches:
                        pitches.append(p)
            if not pitches:
                continue
            r_hira = to_hiragana(reading if reading else headword)
            if reading:
                target = by_pair.setdefault((headword, r_hira), [])
                for p in pitches:
                    if p not in target:
                        target.append(p)
                if headword == reading or to_hiragana(headword) == r_hira:
                    kt = by_kana.setdefault(r_hira, [])
                    for p in pitches:
                        if p not in kt:
                            kt.append(p)
            else:
                target = by_pair.setdefault((headword, r_hira), [])
                kt = by_kana.setdefault(r_hira, [])
                for p in pitches:
                    if p not in target:
                        target.append(p)
                    if p not in kt:
                        kt.append(p)
    return by_pair, by_kana


def match_pitches(entry, kanji, r, by_pair, by_kana):
    """Find pitch accent numbers for a JMdict kana item `r` within `entry`."""
    r_text = r["text"]
    r_hira = to_hiragana(r_text)
    applies = r["appliesToKanji"]
    applicable = [k for k in kanji if "*" in applies or k["text"] in applies]
    applicable.sort(key=lambda k: not k["common"])

    raw = None
    for k in applicable:
        found = by_pair.get((k["text"], r_hira))
        if found:
            raw = found
            break

    if not raw:
        is_uk = not kanji or any("uk" in s["misc"] for s in entry["sense"])
        if is_uk:
            raw = by_pair.get((r_text, r_hira)) or by_kana.get(r_hira)

    if not raw:
        return []
    max_mora = mora_count(r_text)
    valid = []
    for p in raw:
        if 0 <= p <= max_mora and p not in valid:
            valid.append(p)
    return valid


def main():
    parser = argparse.ArgumentParser(description="Extract JMdict definitions to TSV")
    parser.add_argument("version")
    parser.add_argument("--accents", help="Path to Kanjium accents.txt")
    args = parser.parse_args()
    version = args.version

    by_pair, by_kana = load_accents(args.accents) if args.accents else ({}, {})

    data = json.load(sys.stdin)
    entries, index, used_tags = [], {}, set()
    matched_readings = 0
    for number, entry in enumerate(data["words"]):
        kanji = [k for k in entry["kanji"] if not SEARCH_ONLY & set(k["tags"])]
        kana = [k for k in entry["kana"] if not SEARCH_ONLY & set(k["tags"])]
        senses = []
        for sense in entry["sense"]:
            tags = list(dict.fromkeys(sense["partOfSpeech"] + sense["misc"] + sense["field"] + sense["dialect"]))
            used_tags.update(tags)
            glosses = "; ".join(clean(g["text"]) for g in sense["gloss"])
            if glosses:
                senses.append(",".join(tags) + "|" + glosses)
        spellings = "・".join(k["text"] + ("*" if k["common"] else "") for k in kanji)
        reading_tokens = []
        for r in kana:
            assert "@" not in r["text"] and "*" not in r["text"], f"Unexpected delimiter in reading {r['text']!r}"
            token = r["text"] + ("*" if r["common"] else "")
            if args.accents:
                pitches = match_pitches(entry, kanji, r, by_pair, by_kana)
                if pitches:
                    matched_readings += 1
                    token += "@" + ",".join(str(p) for p in pitches)
            reading_tokens.append(token)
        entries.append("\t".join([spellings, "・".join(reading_tokens)] + senses))
        for word in entry["kanji"] + entry["kana"]:
            index.setdefault(word["text"], []).append((not word["common"], number))
    if len(entries) < MIN_ENTRIES:
        sys.exit(f"Only {len(entries)} entries in JMdict {version}: is the release broken?")
    if args.accents and matched_readings < MIN_ACCENT_MATCHES:
        sys.exit(f"Only {matched_readings} readings matched pitch accents: check {args.accents}")
    print(f"# JMdict {version}")
    # Descriptions without their asides: "noun (common) (futsuumeishi)" -> "noun"
    tags = {code: re.sub(r"\s*\([^)]*\)", "", clean(text)) or clean(text) for code, text in data["tags"].items()}
    print("\t".join(["#tags"] + [f"{code}={tags.get(code, code)}" for code in sorted(used_tags)]))
    for line in entries:
        print(line)
    print("#index")
    # Sorted by code point, which is the byte order of UTF-8: the viewer finds words by binary search
    for word, numbers in sorted(index.items()):
        print(f"{word}\t{','.join(str(n) for _, n in sorted(set(numbers)))}")
    print(f"JMdict {version}: {len(entries)} entries, {len(index)} words, {matched_readings} pitched readings", file=sys.stderr)


if __name__ == "__main__":
    main()
