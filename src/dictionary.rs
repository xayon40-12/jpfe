//! Word definitions from JMdict and kanji from KANJIDIC2, as extracted by `scripts/fetch-jmdict.sh`
//! (see `scripts/jmdict-definitions.py` and `scripts/kanjidic.py` for the file formats).
//!
//! Like [`crate::tokenizer::Headwords`], the files are kept as they are and searched by binary search,
//! which takes far less memory than maps of their words (this matters in a browser on a phone).

use std::borrow::Cow;
use std::collections::HashMap;

use anyhow::{bail, Context, Result};

/// The definitions file, downloaded by the web viewer with the dictionary.
pub const DEFINITIONS_FILE: &str = "definitions.tsv";
/// The kanji file, downloaded by the web viewer with the dictionary.
pub const KANJI_FILE: &str = "kanji.tsv";

/// Start offsets of the lines of `text[start..end]`, which must end with a line break if not empty.
fn line_starts(text: &str, start: usize, end: usize) -> Result<Vec<u32>> {
    let mut starts = Vec::new();
    let mut at = start;
    while at < end {
        starts.push(u32::try_from(at).context("dictionary file too large")?);
        at += text[at..end].find('\n').map_or(end - at, |i| i + 1);
    }
    Ok(starts)
}

/// The line starting at `start`, without its line break.
fn line_at(text: &str, start: u32) -> &str {
    let rest = &text[start as usize..];
    &rest[..rest.find('\n').unwrap_or(rest.len())]
}

/// Index of the line whose first field is `key`, in lines sorted by it.
fn find_sorted(text: &str, lines: &[u32], key: &str) -> Option<usize> {
    lines
        .binary_search_by(|&start| {
            let line = line_at(text, start);
            line[..line.find('\t').unwrap_or(line.len())].cmp(key)
        })
        .ok()
}

/// The words of a `・`-separated field of spellings, those followed by "*" (common words) also added
/// to `common`.
fn words<'a>(field: &'a str, common: &mut Vec<&'a str>) -> Vec<&'a str> {
    field
        .split('・')
        .filter(|w| !w.is_empty())
        .map(|w| match w.strip_suffix('*') {
            Some(word) => {
                common.push(word);
                word
            }
            None => w,
        })
        .collect()
}

/// The readings of a `・`-separated field (`<reading>[*][@<p1>,<p2>,...]`), returning the readings
/// and their pitch accent numbers, while adding common readings to `common`.
fn readings_with_pitch<'a>(field: &'a str, common: &mut Vec<&'a str>) -> (Vec<&'a str>, Vec<Vec<u8>>) {
    let mut readings = Vec::new();
    let mut pitch = Vec::new();
    for token in field.split('・').filter(|w| !w.is_empty()) {
        let (word_part, pitch_part) = token.split_once('@').unwrap_or((token, ""));
        let reading = match word_part.strip_suffix('*') {
            Some(word) => {
                common.push(word);
                word
            }
            None => word_part,
        };
        let pitches = if pitch_part.is_empty() {
            Vec::new()
        } else {
            pitch_part.split(',').filter_map(|p| p.parse::<u8>().ok()).collect()
        };
        readings.push(reading);
        pitch.push(pitches);
    }
    (readings, pitch)
}

/// The first line, which names the release: `# <name> <version>`.
fn version(text: &str, name: &str) -> Result<String> {
    let first = text.lines().next().unwrap_or_default();
    let version = first.strip_prefix(&format!("# {name} ")).with_context(|| format!("Not a {name} file"))?;
    Ok(version.to_string())
}

/// JMdict entries, found by any of their spellings or readings.
pub struct Definitions {
    text: Cow<'static, str>,
    /// Start of each entry's line, by entry number
    entries: Vec<u32>,
    /// Start of each index line, sorted by word
    index: Vec<u32>,
    /// Description of each part-of-speech or usage tag
    tags: HashMap<String, String>,
    pub version: String,
}

/// A dictionary entry: a word, its other spellings and readings, and its meanings.
#[derive(Debug, PartialEq)]
pub struct Entry<'a> {
    /// Kanji spellings, the most common first (none for words only written in kana)
    pub spellings: Vec<&'a str>,
    pub readings: Vec<&'a str>,
    /// Pitch accent downstep positions for each reading in `readings` (empty when unknown)
    pub pitch: Vec<Vec<u8>>,
    pub senses: Vec<Sense<'a>>,
    /// Those of its spellings and readings that are common words (JMdict's priority tags: news1, ichi1, spec1…)
    pub common: Vec<&'a str>,
}

#[derive(Debug, PartialEq)]
pub struct Sense<'a> {
    /// Part of speech and usage codes (`n`, `v5r`, `uk`…): see [`Definitions::tag`]
    pub tags: Vec<&'a str>,
    /// English glosses, separated by "; "
    pub glosses: &'a str,
}

impl Definitions {
    pub fn parse(text: impl Into<Cow<'static, str>>) -> Result<Self> {
        let text = text.into();
        let version = version(&text, "JMdict")?;
        let mut lines = text.split_inclusive('\n').skip(1);
        let tag_line = lines.next().unwrap_or_default();
        let Some(tag_fields) = tag_line.trim_end().strip_prefix("#tags") else { bail!("JMdict definitions: no tags line") };
        let tags = tag_fields
            .split('\t')
            .filter_map(|t| t.split_once('='))
            .map(|(code, description)| (code.to_string(), description.to_string()))
            .collect();
        let entries_start = text.find('\n').map_or(text.len(), |i| i + 1) + tag_line.len();
        let marker = "\n#index\n";
        let Some(marker_at) = text[entries_start.saturating_sub(1)..].find(marker).map(|i| i + entries_start - 1) else {
            bail!("JMdict definitions: no index");
        };
        let entries = line_starts(&text, entries_start, marker_at + 1)?;
        let index = line_starts(&text, marker_at + marker.len(), text.len())?;
        Ok(Self { text, entries, index, tags, version })
    }

    /// The definitions extracted when building (needs the `embed-dict` feature).
    #[cfg(feature = "embed-dict")]
    pub fn embedded() -> Self {
        Self::parse(include_str!(env!("JPFE_JMDICT_DEFINITIONS"))).expect("the embedded JMdict definitions are valid")
    }

    /// Every entry spelled or read `word`, those where it is a common word first.
    pub fn lookup(&self, word: &str) -> Vec<Entry<'_>> {
        let Some(i) = find_sorted(&self.text, &self.index, word) else { return Vec::new() };
        let line = line_at(&self.text, self.index[i]);
        let numbers = line.split_once('\t').map_or("", |(_, n)| n);
        numbers
            .split(',')
            .filter_map(|n| self.entries.get(n.parse::<usize>().ok()?))
            .map(|&start| {
                let mut fields = line_at(&self.text, start).split('\t');
                // Spellings, then readings (with optional @p1,p2 pitch), each followed by "*" when common
                let mut common = Vec::new();
                let spellings = words(fields.next().unwrap_or_default(), &mut common);
                let (readings, pitch) = readings_with_pitch(fields.next().unwrap_or_default(), &mut common);
                let senses = fields
                    .map(|sense| {
                        let (tags, glosses) = sense.split_once('|').unwrap_or(("", sense));
                        Sense { tags: tags.split(',').filter(|t| !t.is_empty()).collect(), glosses }
                    })
                    .collect();
                Entry { spellings, readings, pitch, senses, common }
            })
            .collect()
    }

    /// The entries of `word` (see [`Self::lookup`]), those of the part of speech `pos` first, as the tokenizer gives it
    /// (UniDic's `助詞`, `動詞`…, or JMdict's for a merged word): the particle は before the noun 歯, also read は.
    pub fn lookup_as(&self, word: &str, pos: &str) -> Vec<Entry<'_>> {
        let mut entries = self.lookup(word);
        // A stable sort: the common words first among those of the part of speech, as among the others
        entries.sort_by_key(|e| !e.is_part_of_speech(pos));
        entries
    }

    /// Whether JMdict has at least one entry spelled or read `word`.
    pub fn contains(&self, word: &str) -> bool {
        find_sorted(&self.text, &self.index, word).is_some()
    }

    /// Whether a word has a JMdict entry, matching the reader's grammar contraction fallback (`ん` → `の`).
    pub fn has_definition(&self, base_word: &str, pronunciation: &str, pos: &str) -> bool {
        if self.contains(base_word) {
            return true;
        }
        matches!(pos, "助詞" | "助動詞")
            && !pronunciation.is_empty()
            && pronunciation != base_word
            && self.contains(pronunciation)
    }

    /// What a tag means ("noun", "Godan verb with 'ru' ending"…), or the tag itself if unknown.
    pub fn tag<'a>(&'a self, code: &'a str) -> &'a str {
        self.tags.get(code).map_or(code, String::as_str)
    }

    /// Pitch accent numbers for `word` read as `reading`, from the first matching entry.
    pub fn pitch_for(&self, word: &str, reading: &str) -> Vec<u8> {
        for entry in self.lookup(word) {
            if entry.spellings.contains(&word) || entry.readings.contains(&word) {
                let pitches = entry.pitch_for(reading);
                if !pitches.is_empty() {
                    return pitches.to_vec();
                }
            }
        }
        Vec::new()
    }
}

impl Entry<'_> {
    /// Pitch accent downstep positions for `reading` in this entry, or empty if unknown.
    pub fn pitch_for(&self, reading: &str) -> &[u8] {
        self.readings
            .iter()
            .position(|&r| r == reading)
            .and_then(|i| self.pitch.get(i))
            .map_or(&[], Vec::as_slice)
    }

    /// Whether some sense of the entry is of the part of speech `pos`, as the tokenizer gives it (UniDic's `助詞`,
    /// `動詞`…, or JMdict's for a merged word); true for a part of speech JMdict does not tell apart.
    pub fn is_part_of_speech(&self, pos: &str) -> bool {
        // JMdict's codes for each part of speech: a code or a code family (`v` for v1, v5r, vs…)
        let codes: &[&str] = match pos {
            "助詞" => &["prt"],
            "助動詞" => &["aux", "aux-v", "aux-adj", "cop"],
            "動詞" => &["v"],
            "形容詞" => &["adj-i", "adj-ix"],
            "形状詞" => &["adj-na"],
            "副詞" => &["adv", "adv-to"],
            "代名詞" => &["pn"],
            "連体詞" => &["adj-pn"],
            "接続詞" => &["conj"],
            "感動詞" => &["int"],
            "接頭辞" => &["pref"],
            "接尾辞" => &["suf", "ctr", "n-suf"],
            "名詞" => &["n", "n-adv", "n-t", "n-pref", "n-suf"],
            "表現" => &["exp"],
            _ => return true,
        };
        let fits = |tag: &str| codes.iter().any(|&code| tag == code || code == "v" && tag.starts_with('v') && tag != "vt" && tag != "vi");
        self.senses.iter().any(|s| s.tags.iter().any(|&t| fits(t)))
    }
}

/// KANJIDIC2 characters, found by kanji.
pub struct Kanjidic {
    text: Cow<'static, str>,
    /// Start of each line after the first, sorted by kanji
    lines: Vec<u32>,
    pub version: String,
}

/// A structural component of a kanji from KanjiVG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KanjiComponent {
    pub element: char,
    /// Underlying semantic character when `element` is a variant radical (e.g. `人` for `亻`)
    pub original: Option<char>,
    pub children: Vec<KanjiComponent>,
}

/// Readings, meanings, and structural components of a kanji.
#[derive(Debug, PartialEq)]
pub struct Kanji<'a> {
    pub literal: &'a str,
    /// On'yomi, in katakana
    pub on: Vec<&'a str>,
    /// Kun'yomi, in hiragana, with a dot before the okurigana (い.きる) and a dash for affixes
    pub kun: Vec<&'a str>,
    /// Readings only used in names
    pub nanori: Vec<&'a str>,
    pub meanings: Vec<&'a str>,
    pub strokes: Option<u32>,
    /// School grade (1–6, 8 for the rest of the jōyō kanji, 9–10 for jinmeiyō kanji)
    pub grade: Option<u32>,
    /// Level of the old JLPT (4 is the easiest, 1 the hardest)
    pub jlpt: Option<u32>,
    /// Rank among the 2,500 most used kanji in newspapers
    pub frequency: Option<u32>,
    /// Component decomposition tree from KanjiVG (empty when atomic or unknown)
    pub components: Vec<KanjiComponent>,
}

fn parse_component_list<'a>(rest: &mut &'a str) -> Vec<KanjiComponent> {
    let mut list = Vec::new();
    while !rest.is_empty() {
        if rest.starts_with(')') {
            break;
        }
        let mut chars = rest.chars();
        let Some(element) = chars.next() else { break };
        if matches!(element, ',' | '=' | '(' | ')') {
            *rest = chars.as_str();
            continue;
        }
        *rest = chars.as_str();
        let original = if let Some(after_eq) = rest.strip_prefix('=') {
            let mut eq_chars = after_eq.chars();
            let orig = eq_chars.next().filter(|c| !matches!(c, ',' | '=' | '(' | ')'));
            if orig.is_some() {
                *rest = eq_chars.as_str();
            }
            orig
        } else {
            None
        };
        let children = if let Some(after_open) = rest.strip_prefix('(') {
            *rest = after_open;
            let children = parse_component_list(rest);
            if let Some(after_close) = rest.strip_prefix(')') {
                *rest = after_close;
            }
            children
        } else {
            Vec::new()
        };
        list.push(KanjiComponent { element, original, children });
        if let Some(after_comma) = rest.strip_prefix(',') {
            *rest = after_comma;
        } else {
            break;
        }
    }
    list
}

/// Parse an encoded KanjiVG component tree (`elem[=orig][(child1,child2)]`).
pub fn parse_components(field: &str) -> Vec<KanjiComponent> {
    if field.is_empty() {
        return Vec::new();
    }
    let mut rest = field;
    parse_component_list(&mut rest)
}

/// Fallback meaning for KanjiVG radical/component glyphs that lack an entry or meaning in KANJIDIC2.
pub fn component_meaning(c: char) -> Option<&'static str> {
    Some(match c {
        '亻' => "person",
        '氵' => "water",
        '扌' => "hand",
        '忄' => "heart",
        '艹' => "grass",
        '⻌' | '辶' => "walk; road",
        '刂' => "knife; sword",
        '灬' => "fire",
        '犭' | '⺨' => "dog",
        '礻' => "altar; spirit",
        '衤' => "clothes",
        '攵' => "strike; tap",
        '冖' => "cover; crown",
        '冫' => "ice",
        '勹' => "wrap",
        '宀' => "roof",
        '广' => "dotted cliff; building",
        '厂' => "cliff",
        '卩' | '㔾' => "seal",
        '厶' => "private",
        '夂' => "go slowly; winter",
        '廴' => "long stride",
        '廾' => "two hands",
        '弋' => "arrow; ceremony",
        '彐' | '⺕' => "snout; pig's head",
        '彡' => "bristles; hair",
        '彳' => "step; going man",
        '虍' => "tiger stripes",
        '隹' => "short-tailed bird",
        '阝' | '⻖' | '⻏' => "mound; village",
        '囗' => "enclosure",
        '凵' => "open box",
        '匚' => "box",
        '冂' => "upside-down box",
        '⺮' => "bamboo",
        '爫' | '⺤' => "claw",
        '⺼' => "meat; moon",
        '⺗' => "heart (bottom)",
        '⻞' => "food; eat",
        '⺦' => "split wood",
        '⺌' | '⺍' => "small; three dots",
        '丷' | '䒑' => "horns; grass top",
        '⺷' | '⺶' => "sheep",
        '丿' | '㇒' => "bend; slash",
        '丨' => "line; rod",
        '丶' => "dot",
        '亅' => "hook",
        '㇆' => "hook stroke",
        '㇁' => "curved hook",
        '𠂉' => "reclining person",
        '𠂊' => "wrap; person top",
        '𠂇' => "left hand",
        '丆' => "cliff-slash",
        'マ' => "katakana ma shape",
        'つ' => "three-dot crown",
        'ヒ' => "spoon",
        'コ' => "box corner",
        '龰' | '歨' => "foot; stop",
        '龶' => "three-bar stem",
        '业' => "tuft; bush",
        '甶' => "head; ghost top",
        '𡗗' => "spring top",
        '𢆉' => "sheep; dry variant",
        '𡰪' => "flag; ruler",
        '㐄' => "stride; opposing feet",
        '㐭' => "granary",
        '巜' => "stream",
        '电' => "lightning; dragon tail",
        '𠦝' => "sun rays; morning",
        '𤇾' | '炏' => "double fire",
        '夋' => "linger; walk slowly",
        '𧘇' => "clothes bottom",
        '夗' => "turn over; bend",
        '𥁕' => "prisoner; vessel lid",
        '𢆶' => "tiny; short threads",
        '壴' => "drum",
        '乡' => "village",
        '犮' => "pull; dog",
        '𬀷' => "radiant sun",
        '菐' => "bush; thicket",
        '𠔉' => "two hands; roll",
        '𠫯' => "three-cluster",
        '䏍' => "bear body",
        '𦥯' => "mortar and hands",
        '𦥑' => "mortar",
        '厽' => "piled earth",
        '堇' => "clay; violet",
        '劦' => "cooperate; triple strength",
        '俞' => "boat; agree",
        '㳟' => "violent; water-rice",
        '殸' => "musical stone; sound",
        '甹' => "speak; graceful",
        '㲋' => "cunning hare",
        '龷' => "twenty; grass base",
        '𣬉' => "fine hair",
        '倠' => "hawk",
        '吅' => "clamor; double mouth",
        '㡭' => "continue",
        '亚' => "Asia; second",
        '夃' => "excess; step",
        '𧶠' => "sell; barter",
        '亩' => "field; acre",
        '习' => "learn; wing",
        '殹' => "medical box; strike",
        '𥝢' => "dark grain",
        '䩗' => "leather; bridle",
        '㑒' => "all; gather",
        '戋' => "small; halberd",
        '夹' => "pinch; clamp",
        '兹' => "this; abundant",
        '閒' => "gap; leisure",
        '𩵋' => "fish",
        '处' => "place; deal with",
        '冎' => "bone; wry mouth",
        '𤴡' => "cloth; bolt",
        '㕡' => "valley; gorge",
        '𤕻' => "awake; bed",
        '𣪘' => "stable; mortar",
        '𪪷' => "ritual vessel",
        '𦍒' => "sheep; reach",
        '巂' => "swallow; mountain",
        '䙳' => "smoke; fire-west",
        '𣶒' => "deep water",
        '桼' => "lacquer",
        '歰' => "astringent; rough",
        '巸' => "chin; bright",
        '𦣝' => "chin",
        '𤍾' => "hearth; fire-hands",
        '𤆍' => "hearth; double fire",
        '疌' => "quick; nimble",
        '㐫' => "skull; fierce",
        '䩻' => "horse bridle",
        '皅' => "flower corolla",
        '⺄' => "second; hook",
        '𦔮' => "ear; wheel side",
        '㒸' => "follow; attain",
        '𠩺' => "split; regulate",
        '𡕰' => "drum; dance",
        '遀' => "follow",
        '显' => "manifest; clear",
        '駦' => "horse; soar",
        '龹' => "roll; fist top",
        '㕚' => "fork; claw",
        '眔' => "eye-water; tears",
        '𩾏' => "wind; phoenix inner",
        '㠯' => "by means of",
        _ => return None,
    })
}

impl Kanjidic {
    pub fn parse(text: impl Into<Cow<'static, str>>) -> Result<Self> {
        let text = text.into();
        let version = version(&text, "KANJIDIC2")?;
        let start = text.find('\n').map_or(text.len(), |i| i + 1);
        let lines = line_starts(&text, start, text.len())?;
        Ok(Self { text, lines, version })
    }

    /// The kanji extracted when building (needs the `embed-dict` feature).
    #[cfg(feature = "embed-dict")]
    pub fn embedded() -> Self {
        Self::parse(include_str!(env!("JPFE_KANJIDIC"))).expect("the embedded KANJIDIC2 file is valid")
    }

    pub fn lookup(&self, kanji: char) -> Option<Kanji<'_>> {
        let i = find_sorted(&self.text, &self.lines, kanji.encode_utf8(&mut [0; 4]))?;
        let mut fields = line_at(&self.text, self.lines[i]).split('\t');
        let literal = fields.next()?;
        let mut list = |separator: &str| -> Vec<&str> {
            fields.next().unwrap_or_default().split(separator).filter(|s| !s.is_empty()).collect()
        };
        let (on, kun, nanori, meanings) = (list("、"), list("、"), list("、"), list("; "));
        let mut number = || fields.next().and_then(|f| f.parse().ok());
        let (strokes, grade, jlpt, frequency) = (number(), number(), number(), number());
        let components = parse_components(fields.next().unwrap_or_default());
        Some(Kanji { literal, on, kun, nanori, meanings, strokes, grade, jlpt, frequency, components })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFINITIONS: &str = "# JMdict 1.0\n#tags\tn=noun\tadj-na=adjectival nouns or quasi-adjectives\n\
        上手*・上て\tじょうず*\tadj-na,n|skillful; skilled\tn|flattery\n\
        上手\tうわて・かみて\tn|upper part\n\
        \tする*\tvs-i|to do\n\
        #index\nうわて\t1\nかみて\t1\nじょうず\t0\nする\t2\n上て\t0\n上手\t0,1\n";

    #[test]
    fn finds_entries_by_spelling_or_reading() {
        let definitions = Definitions::parse(DEFINITIONS).unwrap();
        assert_eq!(definitions.version, "1.0");
        let entries = definitions.lookup("上手");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].spellings, ["上手", "上て"]);
        assert_eq!(entries[0].readings, ["じょうず"]);
        assert_eq!(entries[0].senses[0], Sense { tags: vec!["adj-na", "n"], glosses: "skillful; skilled" });
        assert_eq!(entries[1].readings, ["うわて", "かみて"]);
        // Common words are marked with a "*" after them
        assert_eq!(entries[0].common, ["上手", "じょうず"]);
        assert!(entries[1].common.is_empty());
        assert_eq!(definitions.lookup("じょうず"), definitions.lookup("上て"));
        let suru = definitions.lookup("する");
        assert!(suru[0].spellings.is_empty());
        assert_eq!((suru[0].readings.clone(), suru[0].common.clone()), (vec!["する"], vec!["する"]));
        assert_eq!(suru[0].senses[0].glosses, "to do");
        assert!(definitions.lookup("下手").is_empty());
        assert_eq!(definitions.tag("n"), "noun");
        assert_eq!(definitions.tag("vs-i"), "vs-i");
    }

    #[test]
    fn contains_and_has_definition_checks_words_and_grammar_contractions() {
        let definitions = Definitions::parse(
            "# JMdict 1.0\n#tags\tn=noun\tprt=particle\n\
            猫*\tねこ*\tn|cat\n\
            \tの*\tprt|possessive particle\n\
            #index\nねこ\t0\nの\t1\n猫\t0\n",
        )
        .unwrap();
        assert!(definitions.contains("猫"));
        assert!(definitions.contains("ねこ"));
        assert!(!definitions.contains("ズビャグォン"));

        assert!(definitions.has_definition("猫", "ねこ", "名詞"));
        assert!(!definitions.has_definition("ズビャグォン", "ずびゃぐぉん", "名詞"));
        // Grammar contraction fallback: ん -> の
        assert!(definitions.has_definition("ん", "の", "助詞"));
        assert!(!definitions.has_definition("ん", "の", "名詞"));
    }

    #[test]
    fn puts_entries_of_the_part_of_speech_first() {
        let definitions = Definitions::parse(
            "# JMdict 1.0\n#tags\tn=noun\n歯\tは\tn|tooth\n\tは\tprt|topic marker particle\n#index\nは\t0,1\n歯\t0\n",
        )
        .unwrap();
        assert_eq!(definitions.lookup("は")[0].spellings, ["歯"]);
        assert!(definitions.lookup_as("は", "助詞")[0].spellings.is_empty());
        assert_eq!(definitions.lookup_as("は", "名詞")[0].spellings, ["歯"]);
        // A part of speech JMdict does not tell apart keeps the usual order
        assert_eq!(definitions.lookup_as("は", "記号")[0].spellings, ["歯"]);
    }

    #[test]
    fn finds_kanji() {
        let kanjidic = Kanjidic::parse(
            "# KANJIDIC2 1.0\n\
            上\tジョウ、ショウ\tうえ、-うえ、あ.げる\t\tabove; up\t3\t1\t4\t35\n\
            休\tキュウ\tやす.む\t\trest\t6\t1\t4\t499\t亻=人,木\n\
            生\tセイ\tい.きる\t\tlife\t5\t\t\t\n\
            語\tゴ\tかた.る\t\tword\t14\t2\t4\t301\t言(口),吾(五(二),口)\n",
        )
        .unwrap();
        let up = kanjidic.lookup('上').unwrap();
        assert_eq!(up.on, ["ジョウ", "ショウ"]);
        assert_eq!(up.kun, ["うえ", "-うえ", "あ.げる"]);
        assert!(up.nanori.is_empty());
        assert_eq!(up.meanings, ["above", "up"]);
        assert_eq!((up.strokes, up.grade, up.jlpt, up.frequency), (Some(3), Some(1), Some(4), Some(35)));
        assert!(up.components.is_empty());
        assert_eq!(kanjidic.lookup('生').unwrap().grade, None);
        assert!(kanjidic.lookup('下').is_none());

        let word = kanjidic.lookup('語').unwrap();
        assert_eq!(
            word.components,
            vec![
                KanjiComponent {
                    element: '言',
                    original: None,
                    children: vec![KanjiComponent { element: '口', original: None, children: vec![] }],
                },
                KanjiComponent {
                    element: '吾',
                    original: None,
                    children: vec![
                        KanjiComponent {
                            element: '五',
                            original: None,
                            children: vec![KanjiComponent { element: '二', original: None, children: vec![] }],
                        },
                        KanjiComponent { element: '口', original: None, children: vec![] },
                    ],
                },
            ]
        );
        let rest = kanjidic.lookup('休').unwrap();
        assert_eq!(
            rest.components,
            vec![
                KanjiComponent { element: '亻', original: Some('人'), children: vec![] },
                KanjiComponent { element: '木', original: None, children: vec![] },
            ]
        );
    }

    #[test]
    fn parses_pitch_accents_and_stays_compatible_without_them() {
        let definitions = Definitions::parse(
            "# JMdict 1.0\n#tags\tn=noun\n\
            橋*\tはし*@2・きょう@1\tn|bridge\n\
            箸*\tはし*@1\tn|chopsticks\n\
            端*\tはし*@0,2\tn|edge\n\
            古い*\tふるい*\tadj-i|old\n\
            #index\nきょう\t0\nはし\t0,1,2\nふるい\t3\n古い\t3\n橋\t0\n端\t2\n箸\t1\n",
        )
        .unwrap();
        let bridge = &definitions.lookup("橋")[0];
        assert_eq!(bridge.readings, ["はし", "きょう"]);
        assert_eq!(bridge.common, ["橋", "はし"]);
        assert_eq!(bridge.pitch_for("はし"), &[2]);
        assert_eq!(bridge.pitch_for("きょう"), &[1]);
        assert_eq!(bridge.pitch_for("unknown"), &[] as &[u8]);
        assert_eq!(definitions.pitch_for("箸", "はし"), vec![1]);
        assert_eq!(definitions.pitch_for("端", "はし"), vec![0, 2]);
        assert!(definitions.lookup("ふるい")[0].pitch_for("ふるい").is_empty());
    }

    #[test]
    fn rejects_other_files() {
        assert!(Definitions::parse("# JMdict 1.0\n上手\tじょうず\tn|skill\n").is_err());
        assert!(Kanjidic::parse("# JMdict 1.0\n").is_err());
    }
}

#[cfg(all(test, feature = "embed-dict"))]
mod embedded_tests {
    use super::*;

    #[test]
    fn embedded_files_have_words_and_kanji() {
        let started = std::time::Instant::now();
        let (definitions, kanjidic) = (Definitions::embedded(), Kanjidic::embedded());
        eprintln!("parsed in {:?}", started.elapsed());
        let entries = definitions.lookup("上手");
        assert!(entries.iter().any(|e| e.readings.contains(&"じょうず") && e.senses[0].glosses.contains("skil")));
        assert!(!definitions.lookup("じょうず").is_empty());
        assert!(!definitions.lookup("食べる").is_empty());
        // The particle は before the noun 歯, read the same
        for particle in ["は", "が", "に", "を", "の", "で"] {
            let first = &definitions.lookup_as(particle, "助詞")[0];
            assert!(first.senses.iter().any(|s| s.tags.contains(&"prt")), "{particle}: {:?}", first.spellings);
        }
        let life = kanjidic.lookup('生').unwrap();
        assert!(life.on.contains(&"セイ"));
        assert!(life.meanings.contains(&"life"));

        assert_eq!(definitions.pitch_for("橋", "はし"), vec![2]);
        assert_eq!(definitions.pitch_for("箸", "はし"), vec![1]);
        assert_eq!(definitions.pitch_for("端", "はし"), vec![0]);
        assert_eq!(definitions.pitch_for("食べる", "たべる"), vec![2]);

        let word = kanjidic.lookup('語').unwrap();
        assert_eq!(word.components.iter().map(|c| c.element).collect::<Vec<_>>(), vec!['言', '吾']);
        let rest = kanjidic.lookup('休').unwrap();
        assert_eq!(rest.components[0].original, Some('人'));
    }
}
