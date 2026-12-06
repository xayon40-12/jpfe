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
  - **`凛と` (`63x`) / `ずいと` (`11x`) — resolved:** `src/tokenizer.rs` splits an undefined `副詞` ending in `と` into stem + particle `と` when JMdict has the stem with CJK kanji or as an adverb (`凛` + `と`, `ずい` + `と`), avoiding non-kanji noun false positives (`じと`, `びくと`).
  - **`秒間` (`37x` in `一秒間`)**: JMdict has `秒` and `間` separately, not `秒間`. Now covered in the reader/flashcard UI by the sub-word decomposition fallback, or optionally by Wiktionary.
- **Item 7 — Full-width / ASCII gaming terms:**
  - Mostly status screens in `蜘蛛ですが.pdf`: `ＬＶ` (`3,052x`), `ｕｐ` (`344x`), `ｎｅｗ` (`141x`). Not in JMdict even in half-width (`JMdict` only has `レベル`, `アップ`, `ニュー`). Decide whether to skip/classify Latin tokens in the reader or look them up in Wiktionary.
- **Item 8 — Slurred contractions & dialect forms:**
  - `うーす` (`173x` in `Re:ゼロ` — `「[うー]す、おはようございます` still fails because UniDic tags `す` as `動詞 為る` and `longest_missing_merge` stops before `為る`), `違ぇ` (`81x`, colloquial `違う`), `ざっけんな` (`29x`), `さっすが` (`7x`), `てらっしゃる` / `でらっしゃる` / `ちゃる` (`4x`).
  - Generic rewrite rules in the tokenizer would be fragile on stutters and dialogue; better left to Wiktionary or accepted as dialect.
- **Minor leftovers:** `ひとめぐり` (`5x` in `Re:ゼロ`, `一巡り` reading that is neither `uk` nor `common`; `一` is `数詞`), `うぅ` (`73x`, vocalization not in JMdict).

## 3. Lightweight Fallback & Unknown-Word Filtering / Export (Implemented)

- **Lightweight fallback in `viewer/src/reader.rs` (`word_ui` — also used by `viewer/src/flashcards.rs`):**
  1. **Sub-word decomposition (`decompose_word`):** splits undefined kanji-containing words (2+ chars, avoiding 1-kana noise) at character boundaries into 2 JMdict entries (`剣神`, `闘神`, `紙束`, `髪色`, `秒間`, etc.), displaying each part's clickable kanji, reading, and first gloss under `"Parts"`.
  2. **Constituent kanji meanings (`Kanjidic::lookup`):** when sub-word decomposition does not match, shows each distinct CJK kanji with clickable link + KANJIDIC2 meanings under `"Kanji"` (covering single-kanji affixes like `閃` and non-decomposable compounds like `瘴毒`).
- **Definition-only vocabulary lists & flashcards:** `Definitions::contains` / `Definitions::has_definition` (`src/dictionary.rs`) filter both CLI/viewer word lists (`src/main.rs`, `viewer/src/book.rs`) and new SRS flashcard candidates (`viewer/src/flashcards.rs`) to words with a JMdict entry.
- **In-app unknown-word debug export:** `src/missing.rs` (`UnknownWordScanner`, shared with `tests/missing_definitions.rs`) powers an incremental `"Export unknown words (.tsv)"` button in the Statistics header (`viewer/src/app.rs`), letting users export missing word/sentence pairs from books we do not have locally.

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

1. *(Done)* Added the `凛と` / `ずいと` rule in `src/tokenizer.rs` and verified against `最果てのパラディン.pdf` (`3,550 → 3,546`, `word` `228 → 227`) and `無職転生.pdf` (`36,021 → 36,017`, `word` `325 → 324`).
2. *(Done)* Implemented the **sub-word + KANJIDIC2 fallback** in `viewer/src/reader.rs` (`word_ui`) with UI/unit tests, plus definition-only filtering, unknown-word `.tsv` export (`src/missing.rs` + `viewer/src/app.rs`), and flashcard card deletion.
3. Download/inspect a Kaikki Japanese Wiktionary dump in `target/` (or scratch) and measure hit rate and compressed size on the remaining `word` + `katakana` entries in `target/missing_definitions/*.tsv` before deciding whether to bundle a Wiktionary delta.
4. Decide on JMnedict only if real-world proper-noun coverage is desired beyond KANJIDIC2 readings.
