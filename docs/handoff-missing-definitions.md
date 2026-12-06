# Missing Definitions & Dictionary Fallbacks: Handoff

This note captures the current state after commit `39283c0` and the items 1–4 follow-up commit, so a new session can pick up directly on the remaining missing-definition work (items 5–8), the lightweight reader fallback, and optional extra dictionaries.

## 1. Current State & How to Run the Audit

Key files:
- `tests/missing_definitions.rs` — `#[ignore]` integration test scanning EPUB/PDF books (`BOOK`, `OUT`, `LIMIT`, `EXAMPLES` env vars) against `Definitions::embedded()`, writing full TSV reports under `target/missing_definitions/<book>.tsv`.
- `src/tokenizer.rs` — `Headwords` (`HeadwordKind`: `Kanji`, `Rare`, `Kana`, `CommonKana`), `longest_missing_merge`, `longest_headword`, `dictionary_word`, `deverbal_verb`, and single-token fallbacks.
- `scripts/jmdict-headwords.py` — generates `target/jmdict/headwords.tsv` (14 MB), including kind `"u"` (`common`, `uk`, `sK`-only, and `sk` search-only kana).
- `src/dictionary.rs` — `Definitions` (`definitions.tsv`) and `Kanjidic` (`kanji.tsv`).
- `viewer/src/reader.rs` (`word_ui` around line 1759) and `viewer/src/usage.rs` — dictionary popup and POS coloring (shared with `viewer/src/flashcards.rs`).

Run the scan on one book or all 6 books in `source/`:
```bash
BOOK=source/無職転生.pdf cargo test --release --test missing_definitions -- --ignored --nocapture
cargo test --release --test missing_definitions -- --ignored --nocapture
```

Post-fix counts across `source/` (zero test failures in `cargo test --workspace` and `cargo test --no-default-features --lib`):

| Book | Checked Tokens | Missing Occ (%) | Unique | `word` (uniq / occ) | `katakana` (uniq / occ) | `proper_noun` (uniq / occ) | `grammar`/`fragment` (occ) | `merged_hint` (occ) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `最果てのパラディン.pdf` | 324,990 | 3,550 (1.09%) | 451 | 228 / 638 | 127 / 1,463 | 96 / 1,449 | 0 | 3 |
| `無職転生.epub` | ~1.26M | 36,026 | 1,514 | 322 / 1,417 | 828 / 12,723 | 361 / 21,883 | 3 | 1 |
| `無職転生.pdf` | ~1.26M | 36,021 | 1,517 | 325 / 1,411 | 828 / 12,723 | 361 / 21,884 | 3 | 1 |
| `蜘蛛ですが.pdf` | — | 13,385 | 823 | 221 / 5,005 | 391 / 3,750 | — | 2 | 0 |
| `陰の実力者になりたくて.pdf` | — | 3,994 | 336 | 75 / 160 | 181 / 1,481 | — | 2 | 0 |
| `Ｒｅ：ゼロから始める異世界生活.pdf` | — | 107,706 | 2,542 | 923 / 5,134 | 1,071 / 33,162 | — | 59 | 232 |

Both `無職転生.epub` and `無職転生.pdf` exhibit the exact same tokenizer behavior (differences are only full-width vs half-width ASCII and 4 `mitemin.net` URL tokens in the EPUB).

## 2. Remaining Non-Genuinely-Absent Entries (Items 5–8)

Items 1–4 from the audit are resolved (4-kanji `名詞` idioms like `五体投地`, tail/middle-missing merges like `クソヤロー` / `おかーさん` / `ありがたみ` / `コンポタ` / `長丁場` / `石コロ` / `言わずもがな`, `sk` kana like `フーッと` / `ふわーっと`, and `じと目` → `ジト目`). What remains in 5–8:

- **Item 5 — Expressions starting with a verb/grammar token:**
  - `言わずもがな` (`57x`) is already fixed.
  - Remaining: `青みがかった` (`10x` — UniDic tags noun `青み` as verb `青む` + `がかった`).
- **Item 6 — UniDic grouping mismatches:**
  - **`凛と` (`63x`) — has a stable tokenizer rule:** UniDic emits `凛と` as a single `副詞`, while JMdict only has `凛`/`凜` (`adj-t`/`n`, without `と`). For an undefined `副詞` ending in `と`, stripping `と` when the stem (`凛`) is in JMdict resolves it cleanly (or splitting into `凛` + `と` if needed for spans/readings).
  - **`秒間` (`37x` in `一秒間`)**: JMdict has `秒` and `間` separately, not `秒間`. Better handled by constituent breakdown or Wiktionary.
- **Item 7 — Full-width / ASCII gaming terms:**
  - Mostly status screens in `蜘蛛ですが.pdf`: `ＬＶ` (`3,052x`), `ｕｐ` (`344x`), `ｎｅｗ` (`141x`). Not in JMdict even in half-width (`JMdict` only has `レベル`, `アップ`, `ニュー`). Decide whether to skip/classify Latin tokens in the reader or look them up in Wiktionary.
- **Item 8 — Slurred contractions & dialect forms:**
  - `うーす` (`173x` in `Re:ゼロ` — `「[うー]す、おはようございます` still fails because UniDic tags `す` as `動詞 為る` and `longest_missing_merge` stops before `為る`), `違ぇ` (`81x`, colloquial `違う`), `ざっけんな` (`29x`), `さっすが` (`7x`), `てらっしゃる` / `でらっしゃる` / `ちゃる` (`4x`).
  - Generic rewrite rules in the tokenizer would be fragile on stutters and dialogue; better left to Wiktionary or accepted as dialect.
- **Minor leftovers:** `ひとめぐり` (`5x` in `Re:ゼロ`, `一巡り` reading that is neither `uk` nor `common`; `一` is `数詞`), `うぅ` (`73x`, vocalization not in JMdict).

## 3. Lightweight Fallback (No Extra Dictionary Needed)

When `entries.is_empty()` in `viewer/src/reader.rs` (`word_ui`, around line 1759 — also used by `viewer/src/flashcards.rs`), the reader currently shows `"Not in the dictionary."` even though both `Definitions` (`lookup.words`) and `Kanjidic` (`lookup.kanji`) are already in memory on desktop and web.

Proposed two-tier fallback inside `word_ui` (zero extra asset size or memory):

1. **Sub-word decomposition (`Definitions::lookup`):**
   - For an undefined word of 2+ characters (especially transparent kanji compounds like `剣神`, `闘神`, `紙束`, `鎧姿`, `髪色`, `黒瞳`, `青髪`, `砂風`, `秒間`, `大岩`, `巨猿`), try splitting at character boundaries into 2 valid JMdict words (requiring both halves to exist in `lookup.words`, preferring longer splits / common entries, avoiding 1-hiragana noise).
   - Display each part with its reading and first gloss(es) under a subtle `"Parts:"` / `"Composed of:"` section instead of only `"Not in the dictionary."` (keeping all kanji clickable).
2. **Constituent kanji meanings (`Kanjidic::lookup`):**
   - For any CJK kanji in the undefined word (especially single-kanji prefixes/suffixes like `吸`, `撃`, `閃`, `晶`, `巨`, `殺`, or compounds where one half has no standalone JMdict entry like `瘴毒` or `邪竜`), show each kanji with its `Kanjidic::lookup(c).meanings` inline so the learner immediately sees the meaning without having to click every character one by one.

Note: `viewer/src/usage.rs` can keep `Part` coloring as-is (`Part::of_unidic` fallback), since this is strictly a presentation fallback when JMdict has no whole-word entry.

## 4. Extra Dictionary Options

After the lightweight fallback, evaluate extra dictionaries against `target/missing_definitions/*.tsv`:

1. **Wiktionary (via Kaikki.org / `wiktextract` Japanese JSONL, CC BY-SA)**
   - **Covers:** colloquial/slang/slurred forms (`うーす`, `ざっけんな`, `さっすが`, `でらっしゃる`), embedded English/RPG abbreviations (`LV`, `up`, `new`), and transparent compounds JMdict omits (`秒間`, `紙束`, `髪色`, `顎先`, `鏡越し`, `決め事`).
   - **Recommended packaging:** build a **JMdict-delta** TSV (extract only entries/forms whose headwords have no JMdict entry in `definitions.tsv`) so `definitions.tsv` / `viewer/assets/dict/*.zst` stays compact for web/mobile.
   - **Integration points:** `jmdict.lock` (pin dump/release + SHA-256), `scripts/fetch-jmdict.sh`, a Python extractor in `scripts/`, `build.rs`, `viewer/build-web-assets.sh`, and `src/dictionary.rs` (`Definitions` fallback or second TSV).
2. **JMnedict (EDRDG via `scriptin/jmdict-simplified`, CC BY-SA 4.0)**
   - **Covers:** ~700k+ real-world proper names (people, places, companies, works) in the same JSON release pipeline as JMdict.
   - **Limitation:** will **not** cover original light-novel names or fantasy lore (`ルーデウス`, `オルステッド`, `剣神`, `闘神`, `アスラ`), which make up most `proper_noun` entries in light novels (~21.9k in `無職転生`, ~69.4k in `Re:ゼロ`).
   - **Size consideration:** ~700k entries would significantly bloat WASM downloads/memory unless filtered (e.g. common/place/historical names or desktop-only/lazy-loaded).

## 5. Suggested Next-Session Plan

1. Add the small `凛と` rule in `src/tokenizer.rs` (undefined `副詞` ending in `と` when the stem is in JMdict) and re-run `missing_definitions` to confirm.
2. Implement the **sub-word + KANJIDIC2 fallback** in `viewer/src/reader.rs` (`word_ui`) with UI/unit tests (and verify in `flashcards.rs` as well).
3. Download/inspect a Kaikki Japanese Wiktionary dump in `target/` (or scratch) and measure hit rate and compressed size on the remaining `word` + `katakana` entries in `target/missing_definitions/*.tsv` before deciding whether to bundle a Wiktionary delta.
4. Decide on JMnedict only if real-world proper-noun coverage is desired beyond KANJIDIC2 readings.
