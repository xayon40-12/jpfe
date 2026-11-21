# Cloud sync and word highlighting: decisions and plan

This document records two features decided on 18 November 2026, before any code was written (both since built: cloud sync below, word highlighting in [decisions-reader.md](decisions-reader.md)): **syncing the viewer through the cloud** and **highlighting the parts of every word in the reader**. It covers what was decided and why, what was rejected, and the order of the work. When the work lands, its decisions move into their commits' history here (or into [decisions-reader.md](decisions-reader.md) for the reader), as the other documents do.

Both features build on the paginated reader with a saved place per book: decision 7 of [decisions-reader.md](decisions-reader.md) and its follow-up.

## Order of the work

1. **Finish the paginated reader** (done: decision 7 of [decisions-reader.md](decisions-reader.md), with the Safari startup fix). The user tried the first version and asked for three fixes:
   - **No drag animation:** a drag switches the page at once, like the arrow keys.
   - **Restored on reload:** the app remembers its view. If the reader was showing a book, reloading reopens the reader on that book at the same page. This is part of the saved settings, so it will be synced.
   - **Where the reader opens:** a book opens at its saved place if it has one, otherwise at its first chapter, which may be chapter 0, a prologue. It no longer depends on *Learned up to*, since readers usually learn a few chapters ahead.
2. **Commit and push** the working reader.
3. **Cloud sync and word highlighting in parallel.** Each runs in its own worktree on its own branch, since both touch `viewer/src/app.rs`: sync adds to the saved state, highlighting adds a reader setting.

## Cloud sync

### Decided: the user's own Dropbox, in an app folder

The settings, the reader's place in each book, the view the app was in, and the books themselves are synced through the user's Dropbox, in a folder only this app can see.

**Why Dropbox:**

- **No server to run, and no cost.** The viewer is a static site on GitHub Pages plus a desktop app, and stays that way.
- **The books stay in the user's own storage.** They are copyrighted, bought files: storing them on a server of ours would mean hosting every user's books.
- **It stays signed in.** Sign-in uses OAuth with PKCE, which needs no secret key, so it works from the web page and from the desktop app. An access token lasts 4 hours, and the app renews it with a refresh token that has no fixed expiry and can be reused, until the user revokes the app. The user only signs in again if they revoke it, or if the browser clears the site's storage, where the token is kept.
- **The app folder permission** limits what a stolen token could reach to that folder.
- **It is fast enough.** Settings and places are one small JSON file, read or written in a single request. Dropbox can report whether anything changed since a cursor (`list_folder/continue`), so checking costs almost nothing. Books are 2–23 MB each, sent once per book per device.
- **It works on every platform**, an iOS or Android app included, with the same HTTP code.

### Rejected or deferred

How long each option keeps the user signed in, for an app that runs in the browser:

| Option | Signed in for | Why not |
|---|---|---|
| **Dropbox** (chosen) | until the app is revoked | |
| OneDrive | 24 hours, fixed (renewing doesn't extend it) | signing in every day |
| Google Drive, `appDataFolder` | about 1 hour without a server of ours | renewing every hour; files are found by id, not path; desktop sign-in is harder |
| iCloud (CloudKit JS) | 30 minutes, or 2 weeks with "Keep me signed in" | see below |
| A server of ours (e.g. Cloudflare Workers, R2, D1) | as long as we choose | we build sign-in and store everyone's books; only reasonable for a single user |

**iCloud, for a future iOS app.** It can be shared between the web and an iOS app through CloudKit, not iCloud Drive. Both use the same container: the iOS app natively, the web page through CloudKit JS, with the data in the user's private database. Deferred, not rejected:

- **Sign-in:** the web version must sign in again at least every 2 weeks.
- **Cost:** it needs the Apple Developer Program ($99 a year).
- **Apple ID required:** Android and Windows users need one.
- **Storage:** the books count against the user's iCloud storage.
- **Tooling:** CloudKit JS is old, with recent forum reports of sign-in bugs on the web.

It can be added later as a second storage provider (see the design below).

### Built: the decisions (20 November 2026, commit "Dropbox sync: settings, places, the view and the books, merged record by record")

The design planned here (a small storage interface, books named by a hash of their file, newest wins record by record) was built as planned. The code is in `viewer/src/sync/` (`mod.rs`: the records and the merge; `engine.rs`: the storage interface and when and how a sync runs; `dropbox.rs`: Dropbox and its sign-in; `account.rs`: signing in and out, and the settings section) and `viewer/src/state.rs` (the saved state, moved out of `app.rs`, and the clock). Setting up the Dropbox app: [dropbox-setup.md](dropbox-setup.md).

**1. A small storage interface** (`Provider` in `engine.rs`): read a file (its contents and revision), write one (overwrite, add only if missing, or update only if it still has a given revision), list every file of the folder with a cursor, list what changed since a cursor, and delete one. Every call answers once through a callback, which suits both `ehttp` on the web and threads on the desktop. Dropbox is the first implementation; CloudKit would be a second one (its records map to files, its change tokens to the cursor). The engine itself knows nothing of Dropbox, and the tests run it against an in-memory folder shared by two simulated devices.

**2. Books named by their contents, beside their local id.** Each book gets the SHA-256 of its original file (the `sha2` crate, pure Rust, which builds for wasm), stored as `hash` in its saved entry. It **sits beside the local id rather than replacing it**: the id stays the key of the book's files in the device's storage (`books/<id>/`), of `reader_books`, of the view and of the order on screen, so none of that changed, and old storage needs no moving of files. Only the synced records are named by hash; `local_doc` and `adopt` (in `sync/mod.rs`) map between the two, and a book downloaded from another device gets the next local id there.

- **Mapping states saved before sync:** a book without a hash gets one the next time its stored file is read: when a new build analyzes it again (which every web update does), or, while signed in to Dropbox, by reading its file once after it is restored (one book at a time). Its place, progress and settings keep their local id, so nothing is lost. Books are only hashed when sync needs it, so users who do not sync pay nothing beyond the next update. Until every local book is hashed, the sync downloads nothing, so that a book this device already has is not downloaded twice.
- **The same file twice is the same book:** opening a file already open says so ("already open, as …") instead of adding it again. Two copies opened before this (with two ids) sync as the first one.

**3. What syncs** (`SyncDoc`, `/state.json` in the app folder): the settings as one record (word-list settings, the plots' log scales, the reader's font size, direction, *Paginate* and *Highlight words*), each book's entry (name, file name, *Learned up to*) or the record of its removal, each book's `BookReaderState`, the `ViewState`, and the books' original files (`/books/<sha256>.<epub|pdf>`). Not synced: analyses and the dictionary (each device rebuilds them), *Show debug information*, which book's statistics are shown, and the Dropbox sign-in, which stays on the device (local storage on the web, `dropbox-token` in the data folder on the desktop).

**4. Merging: newest wins, record by record.** Each record carries when it last changed (milliseconds since 1970): the places and the view already did (decision 7 of [decisions-reader.md](decisions-reader.md)); the settings got `settings_modified`, and each book entry `modified`. Two copies merge by keeping, for each record, the one changed last; at the same time, the one whose JSON sorts last, so that every device keeps the same copy. Reading book A on the phone and book B on the computer keeps both places (tested).

- **Old state files load:** every new field has a default. A state saved before sync gets the oldest possible time (1) for its settings, if they differ from the defaults, and for its books: they win over a new device's defaults (which are not synced at all until changed), and lose to any change made since.
- **Removing a book removes it everywhere:** it leaves a record of its removal with its time (`removed` in the saved state, `removed: true` in the synced entry), so another device that still has it removes it too, rather than uploading it again; the device that syncs the removal deletes its file from Dropbox. The removal records are kept (a hash and a time each). A book added again later is stamped after its removal, so it comes back everywhere (tested). If the removed book is open in the reader on another device, it is removed there once the reader leaves it.
- **Clock skew:** times are used as given, but a change made on a device is stamped `max(now, the record's time + 1)` (`stamp` in `state.rs`): a change always replaces the record it changes, even one stamped in the future by a device whose clock is ahead, so no record is ever frozen by a future time. What a skewed clock can still do is win a conflict between two changes made without either device seeing the other's, as any newest-wins rule does.

**5. Dropbox.** App folder access only; OAuth 2 with PKCE (S256) and `token_access_type=offline`, with no app secret anywhere. Access tokens (4 hours) are renewed with the refresh token when they have less than 5 minutes left, or when Dropbox refuses one; a refused refresh token (the app revoked) signs the device out, saying so.

- **Web:** the page goes to Dropbox and comes back to its own address (origin and path) with a code; the PKCE verifier and a random `state` wait in the tab's session storage, and the code is exchanged when the page loads, then removed from the address. The refresh token is kept in local storage.
- **Desktop: Dropbox's no-redirect flow**, where the browser shows a code that the user pastes into the app. Rather than a loopback redirect on 127.0.0.1: Dropbox matches redirect URIs exactly, so the port would be fixed and registered, and a busy port would break signing in; the pasted code needs no listening socket, no extra redirect URI, and works whatever the browser and firewall. It costs one paste, once per device.
- **The state file is written only over the revision read** (`mode: update` with the revision, `strict_conflict`), or only if missing (`add`): if another device wrote in between, the sync starts over from reading it, so no update is lost (tested). Book files are written with `overwrite`, since their name is their contents. Single uploads are enough: books are 2–23 MB and Dropbox takes 150 MB in one request (larger files are reported, not uploaded); upload sessions are not needed.
- **CORS** was checked against Dropbox's servers (preflight requests, with no account): `content.dropboxapi.com` allows the `Authorization`, `Content-Type` and `Dropbox-API-Arg` headers and exposes `Dropbox-API-Result` (which carries the downloaded file's revision); `api.dropboxapi.com` and the token endpoint allow `Authorization` and `Content-Type`. So the headers are used, not the `arg` query parameter. `Dropbox-API-Arg` escapes anything outside ASCII.
- **HTTP:** `ehttp` on both, as it also works natively (with `ureq`, on a thread per request), so the code is the same.
- **The app key** is read at compile time from `JPFE_DROPBOX_APP_KEY` (`option_env!`); without it, the settings say sync is not available in this build. The Pages workflow passes the repository variable `DROPBOX_APP_KEY`.

**6. When it syncs:** at startup once signed in (a full sync); 3 s after the last local change (a page turn, a setting, a book added or removed), pushed directly against the revision of the last sync; when the page is hidden or closed (`visibilitychange` and `pagehide`), from the event handler itself since a hidden page draws no more frames, with the records given at the last change (best effort: the browser may cancel the request when the page closes; what was not pushed is pushed at the next start, and keeps its time); every minute, a cheap `list_folder/continue` check, which leads to a full sync only if something changed; every 10 minutes, a full sync anyway. After an error, it retries after 15 s, doubling up to 10 minutes; **Retry** retries at once. Errors never block the app: everything is saved locally first, and sync only reads and writes on the side.

- **Books from other devices** download in the background, one at a time, after the records: each is checked against its hash, stored, and analyzed like an opened file (the sidebar shows "Downloading … from Dropbox…"). A book listed by another device whose file is not uploaded yet waits ("waiting for another device to upload").
- **A book being read never jumps.** A newer place from another device applies at once to books not showing in the reader (and to a book left in the reader behind the statistics, which then reopens at that place). For the book showing, the reader stays where it is, and a line under its bar offers it: "Newer place from another device: chapter … — Go there / Stay here". Turning a page, or *Stay here*, keeps this device's place, stamped after the offered one, so it is synced as the newest; leaving the reader takes the offered place, so the book opens there next time. Asking rather than applying, because the user may be reading on both, and a page that changes under the eyes loses their place; applying on leaving, because the user then comes back to the latest place. The same holds for the view: another device's view is taken only by the first sync after startup, before this device has shown the reader or switched views, so the app can reopen where the user last was, on any device, without ever switching views under them.

**7. The UI:** a "Dropbox sync" section in the settings window (statistics or reader), above *Show debug information*: *Sign in to Dropbox* when signed out (with why, after an error or a revoked sign-in); when signed in, the status line (syncing, "Synced 2 min ago", or the error), the books waiting to upload or download, *Sync now* (*Retry* after an error) and *Sign out*. It fits a phone screen (checked at 375 points wide).

**Tested:** unit tests for the merge (newest wins per record, the same copy on a tie whichever way round, removals against older and newer entries, places of removed books dropped), old state files loading, the local id to hash mapping and back, the reader-open rule, and a future timestamp; and two devices syncing through an in-memory provider (a place on each, a book added on one and removed on the other then added again, conflicting settings, a write in between, the offered place, an offline provider retried, the cheap check). In the browser, without a Dropbox key: the app works with sync shown as not available, an old state with a book and a place migrates (the book gets the hash of its file, the place and settings are kept, the reader reopens there), and a page turn and a setting change are stamped. With a dummy key: the signed-out section on a phone, a sign-in coming back with a wrong `state` refused (and removed from the address), and a refused refresh token signing the device out with the app working on.

**8. Tried with the real Dropbox (21 November 2026, commits "Sync: say what differs when a downloaded book is damaged" and "Stored files written exactly once; damaged copies never synced").** The user created the Dropbox app and signed in from Safari and Chrome on `localhost:8769`: sign-in, settings and places synced at once, but Chrome refused the book Safari had uploaded ("the downloaded file is damaged"). The error now says what differs (expected and received SHA-256 and size, the HTTP status and type, Dropbox's size and content hash), and it showed 14,714,586 bytes for a 7,357,293-byte PDF: exactly twice, intact in transit, so stored twice over by Safari.

- **The cause, in the storage, not the sync:** files are written to the browser's storage in 4 MB parts, and each part was given to the writable stream as a view (`subarray`) of the whole file; Safari wrote each view's whole buffer, so a file of two parts was stored twice (three parts, three times). Safari only recently gained `createWritable` outside workers, which is why the worker path, used before, never did it, and Chromium writes views correctly. Each part is now a copy (`slice`), every write checks the stored size and writes again through the worker if it differs, and the worker truncates to the exact length. **This also fixes main:** its stored books and analyses over 4 MB written by Safari were affected the same way (the analyses' format hid it, and a book is only read again when a new build analyzes it).
- **Never syncing a damaged copy:** a book's stored file is checked against its hash before it is uploaded; a damaged one is reported ("the copy stored in this browser is damaged … open the file again to repair it"), and opening the file again replaces it. A download that differs from what Dropbox stores is an error, retried; a file in Dropbox that is not the book its name says is deleted by the device that downloads it, so that a device with the right file uploads it again.
- After the fix, the user repaired Safari's copy, and books downloaded between Safari and Chrome.

**Not tried yet:** the desktop app's sign-in (the pasted code) and sync.

### Still open

- **The desktop app with the real Dropbox** (see [dropbox-setup.md](dropbox-setup.md)): its sign-in with a pasted code, and syncing with the web.
- **Desktop close:** the desktop app does not push on quitting; a change made in the last 3 s is pushed at the next start.
- **Removal records are kept forever** (a few dozen bytes each); they could be dropped after a year.
- **CloudKit**, for an iOS app, as a second provider (see above).

## Word highlighting in the reader

Built: its decisions (the parts and their colors, the corner rule) are now decision 8 of [decisions-reader.md](decisions-reader.md), with what is left open (names UniDic does not know, which show as plain nouns; okurigana shading; the default and the colors, not reviewed by the user yet).

### Survey: colors against the dictionary window (19 November 2026)

The user saw the highlight and the dictionary window disagree (家 and 心 colored as suffixes, 伊達 as a name). A survey of the six books compared each word's color with the part of speech of the JMdict entry the window showed: 92.4% agreed, 3.2% had no entry, 4.4% disagreed (UniDic's nouns that are な-adjectives or adverbs in JMdict, grammar shown in another sense, suffixes standing alone, common words tagged as names). It also found two tokenizer bugs, which affected word lists too, both fixed (commit "Read the word after a full-width space, and each word in its sentence": decisions 18 and 19 of [word-grouping.md](word-grouping.md)):

- **Paragraph indents** (fixed: every non-ASCII space reaches UniDic as ASCII spaces, also inside a paragraph, after ！ and ？). UniDic read the full-width space starting a paragraph (418,384 of them) as a noun, and the word after it became a suffix with a wrong reading: 　心は → 心【しん】, 　家で → 家【か】, 　人を → 人【にん】 (8,046 words).
- **Readings cached by dictionary form** (fixed: each occurrence takes UniDic's reading in its sentence; the kana spelling, homograph and じる rules are kept). One misreading stuck to later occurrences: 1.81% of single-token words got another reading than UniDic gives in context (心 しん for こころ 3,886 times). The window picks its entry by this reading, so it showed the wrong entry too.

The rule the user then chose, and its results, are decision 9 of [decisions-reader.md](decisions-reader.md).

## Reader quirks: investigation (21 November 2026)

The user found four quirks in the reader on 20 November 2026, on the first page of the prologue of 無職転生 and in chapter 3 (第三話「魔術教本」). They were investigated before any fix: each item below gives the cause, how often it happens and the possible fixes. **The user then chose fixes 1A, 3A (with the heading left out of EPUB chapters) and 4**, now built: decisions 20 and 21 of [word-grouping.md](word-grouping.md) and decision 10 of [decisions-reader.md](decisions-reader.md). Checked in the web build on the 無職転生 EPUB: no empty column between paragraphs, the title shown once, 逆に opening 逆 with "adverb (に)" and "as used here: な-adjective", 励むべきだ showing "should (べき)". Counts are over the six test books. 無職転生 is counted twice, once as its EPUB and once as its PDF, unless the five distinct books are given.

### 1. The に of 逆に shown as だ

**Cause.** UniDic tags 逆 `名詞,普通名詞,形状詞可能` (a noun that can be a な-adjective) and the に after it `助動詞,助動詞-ダ,連用形-ニ` (the copula's continuative form, as in 静かに). `is_ending` attaches the copula only after a 形状詞 (ぼっこぼこに is ぼっこぼこ, "adverb (に)", in the same sentence). After a noun it does not (decision 2 of word-grouping: nouns take nothing else). So に stays a word of its own, kind Grammar, whose `base_word` is UniDic's orthBase, だ. The window shows `base_word` and its entries (だ, then た and 兊【だ】, which JMdict also reads だ). It never shows the surface に. JMdict merging does not make 逆に either: `longest_headword` skips a run that ends in an auxiliary, and `longest_expression` needs a particle inside the run.

**How often.** Standalone copula に right after a 形状詞可能 noun: 13,090 in the six books (12,414 after a plain one, 676 after a サ変形状詞可能 one), about 11,300 in the five distinct books. The most common: 別に 1,288, 風に 881, 逆に 661, 勝手に 579, 急に 351, 普通に 351, 自由に 268, 無駄に 263, 慎重に 231. Of these, 4,051 are JMdict adverbs written in kanji (16 headwords: 別に, 逆に, 勝手に, 普通に, 急に, 自由に, 馬鹿に, 不意に, 変に…). The same happens to な after these nouns (13,808 standalone な). It also happens to every standalone copula after a noun (学生で, 何だろう: 268,000 in all), where showing だ is right but says nothing of the form.

**Fixes:**

- **A. Attach the copula's に and な to a 形状詞可能 noun** (tokenizer: `is_ending`), as after a 形状詞. 逆に would be 逆, "adverb (に)". The window opens 逆 when に is clicked, and に takes the ending color inside 逆's rectangle. Only に (連用形-ニ) and な (連体形) would attach: they mark the な-adjective use without doubt, while だ, で and だった after these nouns can be the noun with the copula (必要だ). This goes against "nouns take nothing else", for nouns UniDic itself marks as possible な-adjectives. The color does not change: rule 5 of `usage` already makes the noun a な-adjective before a copula. Word lists should not change: the copula is counted as grammar under だ whether it is a word or an affix. This needs the six-book CLI diff.
- **B. Merge the JMdict adverbs X+に into one word** (tokenizer: an expression rule). 逆に means "conversely" and 別に "(not) particularly". Their glosses share nothing with 逆 and 別, so they are words to learn. But 勝手に, 自由に and 急に are just the な-adjective with に. Merging all 16 would move 4,051 occurrences away from 逆, 別, 勝手, 普通… A rule like decision 3's (merge only when the entry shares no gloss with the noun's) would keep 別に and 逆に and leave the rest. This changes word lists.
- **C. Say what the form is** (no effect on word lists). Either the tokenizer gives standalone copulas a form as it does for endings ("adverb (に)", "te-form (で)", "before a noun (な)", "conditional (なら)": `own_form` already gives だろう "presumptive"), or the window shows the surface first when it differs from the base form ("に, form of だ"). C helps with every standalone copula. A or B is still needed for 逆に to open 逆.

Proposed: A, plus C for the copulas that stay standalone after nouns. B (limited to 別に and 逆に) is for the user to decide.

**Done: A** (decision 20 of word-grouping). B and C were not taken up. The six books' CLI outputs are unchanged.

### 2. Columns that end at 、

**Cause: the book's own layout.** The prologue is written in short paragraphs, many of them ending at a comma. In the EPUB (WebToEpub, from 小説家になろう) each is its own `<p>`:

```
<p id="L3">　つい三時間ほど前までは住所不定ではない、</p>
<p id="L4">　ただの引きこもりベテランニートだったのだが、</p>
<p id="L7">　兄弟たちの奸計にハマり、見事に家を追い出された。</p>
<p id="L8"><br /></p>
<p id="L9">　床ドンと壁ドンをマスターし、</p>
<p id="L10">　家で傍若無人に振舞っていた俺に味方はいなかった。</p>
```

The PDF draws each of these as an indented line of its own, and the PDF extraction keeps it a paragraph: it does not reach the full width of 30 characters, and the next line is indented. Both extractions give the same paragraphs, and the reader starts a new column for each one. 床ドンと壁ドンをマスターし、 / 家で傍若無人に… are two paragraphs in both files. 兄弟たちの奸計にハマり、見事に家を追い出された。 is one paragraph of 25 characters in both: it breaks after 、 only when a column holds 12 or 13 cells (with 12, the 、 hangs past the end), so that break was the column length.

**How often.** 無職転生 has 3,966 paragraphs that end in 、 (EPUB; 3,959 in the PDF), out of 133,837 paragraphs. 3,847 of them are followed by an indented paragraph and the rest by dialogue. Re:ゼロ has 14,615, almost all a narration clause before dialogue (「). The other books have 22 to 237.

**Fix:** none proposed, and none made. Joining a paragraph that ends in 、 with the next one would rewrite the author's layout. No join or split bug was found: in 無職転生's PDF, the lines ending in 、 that are not followed by an indented line (230) are followed by dialogue or a page number, in every sample checked.

### 3. Spacing in the EPUB

**Cause: the newlines between the XHTML's tags.** `clean_xhtml` (`src/epub.rs`) turns `</p>` and `<br/>` into line breaks, and keeps the source's own newline after each `</p>`. So every paragraph is followed by an empty line, and a blank paragraph `<p><br /></p>` (the author's blank line) becomes four empty lines: "追い出された。\n\n\n\n\n　床ドン". The reader makes an empty column of each empty line. The PDF has no blank lines at all: the なろう PDF does not draw the web version's blank lines, so its scene breaks are lost at the source. Only a line holding a lone full-width space shows as an empty line.

**There is no space after ハマり、.** Both files have ハマり、見事に with nothing between them, and the two extractions are the same there. In vertical text the reader draws 、 in the top-right corner of its own cell (`VerticalForm::Shifted(0.55, -0.55)`), as printed books do, so most of that cell looks empty. That is the likely "blank cell" (*not confirmed*: the same text is drawn the same way from the PDF). Full-width spaces after 、 are rare: 7 in the whole EPUB. After ！ and ？ there are 2,563, which is Japanese typesetting: the reader is right to draw them.

**How much.** In 無職転生's EPUB: 426,439 lines, of which 292,313 are empty (69%). The markup has 133,837 text paragraphs, 52,353 `<p><br /></p>` and 165 paragraphs holding only a full-width space. Blank paragraphs come in runs of 1 (45,588 times), 2 (3,193), 3 (106) and up to 14. The PDF has 458 empty lines in 141,964.

**Fixes:**

- **A. Extraction (proposed):** drop ASCII whitespace between tags (`>[\r\n\t ]+<` → `><`, never the full-width space), and a `<br/>` that ends a `<p>` or `<div>` (so `<p><br/></p>` is one empty line, as a browser shows it). Tried on 無職転生's EPUB: 426,439 lines become 187,288, and 292,313 empty lines become 53,162 (one per blank paragraph). Paragraphs then follow each other like the PDF's, and scene breaks show as one empty column. The words are the same: over the 286 chapters (1,266,417 words), every word's text, key, kind and forms are identical. UniDic skips line breaks, and merging already stops where tokens are not next to each other. So word lists do not change. Spans move, since the text is shorter. A saved reading place is found again by its text (`find_place`), and stored analyses are redone because the viewer's build hash changes with the code.
- **B. Also collapse runs of empty lines** to one (in the extraction, or in the reader's layout, which can skip empty paragraphs without touching spans). This only matters for the 3,332 runs of 2 or more blank paragraphs left after A. Optional.
- **C. Reader only:** draw an empty line narrower than a column (as PDF page numbers are drawn half size). This changes how breaks look, not how many there are.

Seen on the way: the EPUB's chapter text starts with its `<h1>` (プロローグ, 第三話「魔術教本」), which the reader shows under the title it already draws, and which word lists count. The PDF's chapter text has no heading.

**Done: A, and the heading** (decision 10 of the reader document). Collapsing runs of blank paragraphs (B) was not done. **The blank cell is the 、's cell:** with highlighting on, ハマり's rectangle ends, the 、 sits in the top-right corner of a cell of its own with no rectangle, and 見事 starts in the next cell.

### 4. Endings with no meaning in the window

**Cause.** `attach_endings` attaches every auxiliary after a verb, adjective or auxiliary (`is_ending`), but `ending_form` and `own_form` give a meaning to only some of them. 励むべきだ is one word: UniDic gives 励む + べき (`助動詞,文語助動詞-ベシ,連体形`) + だ (`助動詞-ダ,終止形`). Both are affixes of 励む (だ attaches because the token before it is an auxiliary), and neither has a form. So the window shows only 励む. In こきやがって, やがっ (`助動詞,五段-ラ行,連用形-促音便`, lemma やがる) has none, and て gives "te-form (て)". In this test sentence JMdict merging made 調子こく of 調子こきやがって; the user's sentence gave 放く.

**How often.** 1,280,823 affixes after a stem in the six books, of which 31,116 have no meaning (2.4%; 25,678 in the five distinct books: 無職転生 5,438, 最果てのパラディン 1,276, 蜘蛛ですが 2,259, 陰の実力者 785, Re:ゼロ 15,920). All of them are auxiliaries. Particles and suffixes all have meanings. Most frequent first, with proposed meanings:

| Auxiliary (UniDic lemma) | Count | Examples | Proposed form |
|---|---|---|---|
| だ, plain form (終止形) | 12,377 | 大丈夫だ, いるようだ, 励むべきだ | "plain (だ)", or none |
| だ, なら (仮定形) | 4,415 | あるなら, するなら | "conditional (なら)" |
| だ, だっ (連用形-促音便) | 2,644 | 好きだった, ようだった | none ("past (た)" follows) |
| だ, じゃ (連用形-融合) | 2,038 | いいじゃない, 好きじゃない | "(じゃ = では)" |
| べし | 4,729 | すべき 562, いうべき, すべく, うべからざる | べき "should (べき)"; べく "in order to (べく)"; べから "must not (べからず)" |
| やがる | 749 | しやがって, きやがった, してやが | "contempt (やがる)" |
| り (classical) | 560 | おける 305, 持てる, 生ける, 至れり | "classical perfect (り)" |
| む (classical) | 480 | 言わん 277, ならん, あらん | "volitional (む)" (わからん, 6, is a UniDic misreading of the negative) |
| てく | 463 | 連れてって, 出てった, 置いてく | "going (てく = ていく)" |
| つう | 440 | しろって, だっつー, つって | "quoting (って)" |
| とる | 365 | しとる, 知っとる, しとった | "ongoing (とる = ている)" |
| たがる | 278 | 会いたがって, 知りたがる | "wants to (たがる)" |
| き (classical) | 275 | 至りし, せし, 忌まわしき, 思いき | "classical past (し)"; after an adjective, UniDic's reading of the classical しき |
| じゃ (dialect) | 156 | すぎじゃ, いんじゃ | "copula (じゃ)" |
| んす | 141 | ありんした, ござりんす | "polite (んす)" |
| たげる | 138 | 言いたげ 103, したげる | "do for someone (たげる = てあげる)"; 言いたげ(な) is たい + げ, misread by UniDic: "seeming to want to (たげ)" |
| しめる | 121 | 知らしめる, 至らしめた | "causative (しめる)" |
| てらっしゃる | 120 | 行ってらっしゃい, してらっしゃる | "ongoing, honorific (てらっしゃる)" |
| たり (classical copula) | 119 | 来たる, 優れたる, 秘めたる | "classical (たる)" |
| なり (classical copula) | 105 | 言うなれば 51 | "if it is (なれば)" |
| や (dialect copula) | 103 | せや, せやったら | "copula (や)" |
| らし | 50 | いたらしき | "seems (らしき)" |
| まじ, じ, なんだ, へん, けり, よる, やす, たる, はる… | 230 | あるまじき, 負けじ, 思わなんだ, あらへん | "must not (まじき)", "will not (じ)", "did not (なんだ)", "negative (へん)"… |

**Fix:** add these to `ending_form` (tokenizer). It changes no word list, since `forms` are only shown by the reader, so the six-book CLI outputs stay the same (still to be checked, as for every tokenizer change). The open question for the user is the plain だ: a line for it would show on 12,000 words, and "plain (だ)" says little. With べきだ the window would say "should (べき)", and だ could stay without a line, or be folded into "should (べきだ)". Consecutive equal forms are already shown once.

**Done** (decision 21 of word-grouping): every auxiliary of the table has its meaning, except the plain だ, which the user chose to leave without a line. The だっ of だった says "copula (だ)". The two misreadings are told apart by the token after the ending: 言いたげ is "seeming to want to (たげ)", and the ん of 話にならん "negative (ん)" (it stays む in word lists). The six books' CLI outputs are unchanged.

**Unsure:** UniDic's reading of some classical forms (思いき 56: perhaps 思い切る cut short; 来たる as たり) and of dialect contractions. The proposed glosses are a learner's approximations, to review.
