#!/usr/bin/env python3
"""Extract Shirabe Jisho flashcard SRS state from an unencrypted iOS backup
into jpfe-viewer's `reviews.jsonl` format (`g = 5` / `GRADE_IMPORTED`).

Usage:
  python3 scripts/shirabe-to-reviews.py <backup_dir> \
      --out-active output_shirabe/shirabe_mushoku_reviews.jsonl \
      --out-all output_shirabe/shirabe_all_reviews.jsonl
"""
import argparse
import datetime
import glob
import json
import math
import os
import plistlib
import sqlite3
import struct
import sys
import tarfile

MS_PER_DAY = 86_400_000
NOON_UTC_MS = 12 * 3_600_000
GRADE_IMPORTED = 5
FSRS6_W20 = 0.1542
RARE_KANJI = {"rK", "sK", "oK", "iK"}
RARE_KANA = {"rk", "sk", "ok", "ik"}


def fsrs_interval_scale(r_target: float, w20: float = FSRS6_W20) -> float:
    factor = 0.9 ** (-1.0 / w20) - 1.0
    return (r_target ** (-1.0 / w20) - 1.0) / factor


def round_interval(s: float, scale: float) -> int:
    return max(1, int(math.floor(s * scale + 0.5)))


def solve_stability(actual_ivl: int, ivl_tenths: int, scale: float) -> float:
    if ivl_tenths <= 3 and actual_ivl == 1:
        return 0.45
    target = round(actual_ivl / scale, 2)
    target = max(0.01, target)
    if round_interval(target, scale) == actual_ivl:
        return target
    # Adjust by +-0.01..0.05 if 2-decimal rounding landed on a half-day boundary
    for delta_hundredths in range(1, 20):
        for sign in (1, -1):
            cand = round(max(0.01, target + sign * delta_hundredths * 0.01), 2)
            if round_interval(cand, scale) == actual_ivl:
                return cand
    return round(actual_ivl / scale, 4)


def load_headwords(path: str) -> dict:
    hw = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            if line.startswith("#"):
                continue
            parts = line.rstrip("\n").split("\t")
            word, reading, pos, kind = parts[0], parts[1], parts[2], parts[3]
            others = parts[4].split("・") if len(parts) > 4 and parts[4] else []
            homos = parts[5].split("・") if len(parts) > 5 and parts[5] else []
            hw[word] = (reading, pos, kind, others, homos)
    return hw


def load_jmdict(tgz_path: str) -> dict:
    with tarfile.open(tgz_path, "r:gz") as tf:
        members = [m for m in tf.getmembers() if m.name.endswith(".json")]
        if not members:
            raise RuntimeError(f"No JSON member found in {tgz_path}")
        data = json.load(tf.extractfile(members[0]))
    return {int(w["id"]): w for w in data["words"]}


def map_entry_to_key(ent: int, jmd_by_id: dict, hw: dict, preferred_spelling: str) -> str:
    entry = jmd_by_id[ent]
    kanas = [k for k in entry["kana"] if not (RARE_KANA & set(k["tags"]))]
    kanas.sort(key=lambda k: not k["common"])
    main_kana = kanas[0]["text"] if kanas else entry["kana"][0]["text"]
    all_kanas = [k["text"] for k in entry["kana"]]

    candidates = []
    if preferred_spelling:
        candidates.append(preferred_spelling)
    non_rare_kanji = [k["text"] for k in entry["kanji"] if not (RARE_KANJI & set(k["tags"]))]
    non_rare_kanji.sort(
        key=lambda t: not next((k["common"] for k in entry["kanji"] if k["text"] == t), False)
    )
    candidates.extend(non_rare_kanji)

    chosen = None
    for cand in candidates:
        if cand in hw:
            r, _pos, kind, _others, _homos = hw[cand]
            if kind in ("k", "a", "u"):
                chosen = cand
                break
            if kind == "r":
                chosen = r
                break
    if chosen is None:
        chosen = main_kana

    # Match jpfe's tokenizer.rs rules:
    # 1. 一人 and 二人 are counted under the counter 人【にん】.
    if chosen in ("一人", "二人"):
        return "人【にん】"
    # 2. Classical -ずる verbs map to modern -じる when JMdict has it.
    if chosen.endswith("ずる"):
        modern = chosen[:-2] + "じる"
        if modern in hw:
            chosen = modern
            if main_kana.endswith("ずる"):
                main_kana = main_kana[:-2] + "じる"

    if chosen in hw:
        r, _pos, kind, _others, homos = hw[chosen]
        if kind == "r":
            return r
        if main_kana in homos:
            return f"{chosen}【{main_kana}】"
        if r not in all_kanas:
            for k in all_kanas:
                if k in homos:
                    return f"{chosen}【{k}】"
    return chosen


def resolve_backup_files(backup_dir: str) -> dict:
    manifest = os.path.join(backup_dir, "Manifest.db")
    if not os.path.exists(manifest):
        raise FileNotFoundError(f"Manifest.db not found in {backup_dir}")
    con = sqlite3.connect(f"file:{manifest}?mode=ro", uri=True)
    rows = con.execute(
        "SELECT relativePath, fileID FROM Files "
        "WHERE domain = 'AppDomain-com.ricoapps.jisho' AND flags = 1"
    ).fetchall()
    con.close()
    if not rows:
        raise RuntimeError("No AppDomain-com.ricoapps.jisho files found in Manifest.db")
    return {rel: os.path.join(backup_dir, fid[:2], fid) for rel, fid in rows}


def detect_backup_day(files: dict) -> int:
    plist_path = files.get("Library/Preferences/com.ricoapps.jisho.plist")
    if plist_path and os.path.exists(plist_path):
        with open(plist_path, "rb") as f:
            pl = plistlib.load(f)
        seen = pl.get("lastSeenCurrent", {})
        ts = seen.get("flashA2.dat")
        if isinstance(ts, (int, float)) and ts > 0:
            return int(ts // 86400)
    return int(datetime.datetime.now(datetime.timezone.utc).timestamp() // 86400)


def convert_backup(
    backup_dir: str,
    jmdict_tgz: str,
    headwords_tsv: str,
    r_target: float,
) -> tuple[list[dict], list[dict], dict]:
    files = resolve_backup_files(backup_dir)
    backup_day = detect_backup_day(files)
    scale = fsrs_interval_scale(r_target)

    hw = load_headwords(headwords_tsv)
    jmd_by_id = load_jmdict(jmdict_tgz)

    # Active deck folder IDs from flashcardList
    active_folders = set()
    fl_path = files.get("Documents/flashcardList")
    if fl_path and os.path.exists(fl_path):
        with open(fl_path, encoding="utf-8") as f:
            fl = json.load(f)
        for deck in fl:
            for fid_str in str(deck.get("f", "")).split(";"):
                fid_str = fid_str.strip()
                if fid_str.isdigit():
                    active_folders.add(int(fid_str))

    # Bookmarks: folder membership + preferred spelling
    bm_folders: dict[int, set[int]] = {}
    bm_pref: dict[int, str] = {}
    bm_path = files.get("Documents/bookmarks")
    if bm_path and os.path.exists(bm_path):
        bcon = sqlite3.connect(f"file:{bm_path}?mode=ro", uri=True)
        for folder, typ, k, p in bcon.execute("SELECT f, t, k, p FROM b").fetchall():
            if typ == 0:
                bm_folders.setdefault(int(k), set()).add(int(folder))
                if p and p != "(null)":
                    bm_pref[int(k)] = p
        bcon.close()

    dat_path = files["Documents/flashA2.dat"]
    with open(dat_path, "rb") as f:
        raw = f.read()
    version = struct.unpack_from("<I", raw, 0)[0]
    if version != 2:
        raise RuntimeError(f"Unsupported flashA2.dat version {version}")

    by_word_all: dict[str, tuple[tuple[int, int, int], dict]] = {}
    by_word_active: dict[str, tuple[tuple[int, int, int], dict]] = {}
    stats = {
        "backup_day": backup_day,
        "total_records": 0,
        "jmdict_records": 0,
        "skipped_non_jmdict": 0,
        "missing_jmdict": 0,
        "active_records": 0,
    }

    for off in range(4, len(raw), 28):
        rec = raw[off : off + 28]
        if len(rec) < 28:
            break
        stats["total_records"] += 1
        ent = struct.unpack_from("<I", rec, 0)[0]
        entry_type, b17, ivl_tenths, due_day, _frac = struct.unpack_from("<BBHHH", rec, 16)
        if entry_type != 0:
            stats["skipped_non_jmdict"] += 1
            continue
        if ent not in jmd_by_id:
            stats["missing_jmdict"] += 1
            continue
        stats["jmdict_records"] += 1

        word_key = map_entry_to_key(ent, jmd_by_id, hw, bm_pref.get(ent, ""))
        target_ivl = max(1, round(ivl_tenths / 10.0))
        last_day = min(due_day - target_ivl, backup_day)
        if last_day >= due_day:
            last_day = due_day - 1
        actual_ivl = due_day - last_day
        s = solve_stability(actual_ivl, ivl_tenths, scale)
        d = round(9.5 - ((max(1, min(31, b17)) - 1) / 30.0) * (9.5 - 2.1), 2)
        t_ms = last_day * MS_PER_DAY + NOON_UTC_MS

        event = {"t": t_ms, "w": word_key, "g": GRADE_IMPORTED, "s": s, "d": d}
        priority = (due_day, ivl_tenths, b17)

        prev_all = by_word_all.get(word_key)
        if prev_all is None or priority > prev_all[0]:
            by_word_all[word_key] = (priority, event)

        if bm_folders.get(ent, set()) & active_folders:
            stats["active_records"] += 1
            prev_act = by_word_active.get(word_key)
            if prev_act is None or priority > prev_act[0]:
                by_word_active[word_key] = (priority, event)

    all_events = sorted((v[1] for v in by_word_all.values()), key=lambda e: (e["t"], e["w"]))
    active_events = sorted((v[1] for v in by_word_active.values()), key=lambda e: (e["t"], e["w"]))
    return active_events, all_events, stats


def write_jsonl(path: str, events: list[dict]) -> None:
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        for ev in events:
            f.write(json.dumps(ev, ensure_ascii=False, separators=(",", ":")) + "\n")


def find_default_jmdict() -> str:
    matches = sorted(glob.glob("target/jmdict/jmdict-eng-*.json.tgz"))
    if not matches:
        raise FileNotFoundError("Could not find target/jmdict/jmdict-eng-*.json.tgz; pass --jmdict-tgz")
    return matches[-1]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("backup_dir", help="Path to unencrypted iPhone backup directory containing Manifest.db")
    ap.add_argument("--jmdict-tgz", default=None, help="Path to jmdict-eng-*.json.tgz")
    ap.add_argument("--headwords", default="target/jmdict/headwords.tsv", help="Path to jpfe headwords.tsv")
    ap.add_argument("--out-active", default="output_shirabe/shirabe_mushoku_reviews.jsonl")
    ap.add_argument("--out-all", default="output_shirabe/shirabe_all_reviews.jsonl")
    ap.add_argument("--r-target", type=float, default=0.85, help="Target retention for interval calibration (default: 0.85)")
    args = ap.parse_args()

    jmdict_tgz = args.jmdict_tgz or find_default_jmdict()
    active_events, all_events, stats = convert_backup(
        args.backup_dir, jmdict_tgz, args.headwords, args.r_target
    )

    if args.out_active:
        write_jsonl(args.out_active, active_events)
    if args.out_all:
        write_jsonl(args.out_all, all_events)

    backup_date = (datetime.date(1970, 1, 1) + datetime.timedelta(days=stats["backup_day"])).isoformat()
    print(f"Backup day: {stats['backup_day']} ({backup_date})")
    print(
        f"flashA2.dat: {stats['total_records']} records "
        f"({stats['jmdict_records']} JMdict, {stats['skipped_non_jmdict']} non-JMdict skipped, "
        f"{stats['missing_jmdict']} missing)"
    )
    print(f"Active deck -> {len(active_events)} unique cards written to {args.out_active}")
    print(f"All JMdict  -> {len(all_events)} unique cards written to {args.out_all}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
