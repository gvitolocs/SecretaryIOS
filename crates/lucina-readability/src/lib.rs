//! Draft feedback only. Never return user prose, rewrite an approved body or open a mailbox.
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const DESCRIPTION: &str = "Check a draft for readability before presenting a new email or revising prose. Returns line-specific suggestions, sentence rhythm and optional sample comparison. No mailbox access or sending. Use only author-provided samples, never incoming mail. English phrasing checks.";
pub const DRAFT_GUIDE: &str = "When drafting a new email or reply, write in the owner's language and match the relationship. Lead with the specific reason, use everyday words and one clear next step when appropriate. Skip canned openings and invented warmth. Use readability on your draft when available. Put locked wording in protected. If the owner provides a style sample, compare against it. Revise only where useful and check the revised wording before showing it. Preserve facts, names, dates, links, citations, quoted replies, agreed wording and signatures exactly. Never rewrite a supplied exact message or an already approved body. Show the draft without scores unless asked. A draft request never authorizes sending.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Plain text draft, up to 64 KiB. Line numbers start at one.
    pub text: String,
    /// Optional example of the author's preferred writing in the same context.
    #[serde(default)]
    pub sample: Option<String>,
    /// Exact passages to exclude, e.g. agreed questions or legal wording.
    #[serde(default)]
    pub protected: Vec<String>,
}

// Same closed set of English function words as the Part 2 comparison.
const WORDS: &str = "a an the and or so but if as than while because that which who what where when why how this these those it its they their them we our us he she you your is was are were be being been has have had do does did can could would will may might must should to in on at for from over under about through between among into after before without during out up also not no nor each all any both more most other some only same such there then therefore however still whether until again per once either even rather very just";

#[derive(Default)]
struct Profile {
    words: usize,
    lengths: BTreeMap<usize, usize>,
    sentences: usize,
    counts: BTreeMap<String, usize>,
    excluded: usize,
    tips: Vec<Value>,
    opener: String,
    repeats: usize,
}

impl Profile {
    fn tip(&mut self, line: usize, advice: &str) {
        if self.tips.len() < 10 {
            self.tips.push(json!({"line":line,"advice":advice}));
        }
    }

    fn sentence(&mut self, line: usize, words: &[String]) {
        if words.is_empty() {
            return;
        }
        self.words += words.len();
        self.sentences += 1;
        *self.lengths.entry(words.len()).or_default() += 1;
        if words.len() > 30 {
            self.tip(line,"Try splitting this sentence where the idea changes. Keep conditions with the request.");
        }
        if self.opener == words[0] {
            self.repeats += 1;
        } else {
            self.opener.clone_from(&words[0]);
            self.repeats = 1;
        }
        if self.repeats == 3 {
            self.tip(
                line,
                "Three sentences start alike. Try leading one with the action or timing.",
            );
        }
        for word in words {
            if WORDS.split_ascii_whitespace().any(|w| w == word.as_str()) {
                *self.counts.entry(word.clone()).or_default() += 1;
            }
        }
        let phrase = format!(" {} ", words.join(" "));
        for (marker, advice) in [
            ("i hope this email finds you well","Consider opening with the reason for writing instead of a generic greeting."),
            ("i am writing to","Try starting with the request or update itself."),
            ("please do not hesitate to","Try a direct invitation such as ‘Feel free to’ or ‘You can’."),
            ("at your earliest convenience","If timing matters, use the actual agreed deadline. Otherwise keep the request simple."),
            ("in order to","Consider shortening ‘in order to’ to ‘to’."),
            ("due to the fact that","Try ‘because’."),
            ("please be advised that","State the update directly if the formal notice is optional."),
            ("i would like to take this opportunity to","Try the main verb directly, e.g. ‘Thank you’."),
            ("kindly revert","If asking for a response, try ‘Could you reply?’"),
        ] {
            if phrase.contains(&format!(" {marker} ")){self.tip(line,advice);}
        }
    }

    fn summary(&self) -> Value {
        json!({"words":self.words,"sentences":self.sentences,"excluded_lines":self.excluded,
            "mean_sentence_words":(10.*self.words as f64/self.sentences as f64).round()/10.})
    }
}

// Mark complete lines intersecting a protected range, including multi-line passages.
fn analyse(text: &str, protected: &[String]) -> Result<Profile, &'static str> {
    if text.len() > 65536 {
        return Err("Use at most 64 KiB per text.");
    }
    let mut mask = vec![false; text.len()];
    for part in protected {
        if !text.contains(part) {
            return Err("A protected passage was not found verbatim.");
        }
        for (start, _) in text.match_indices(part) {
            mask[start..start + part.len()].fill(true);
        }
    }
    let mut p = Profile::default();
    let mut offset = 0;
    let (mut history, mut fenced, mut quoted) = (false, false, false);
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        let line = index + 1;
        let locked = mask[offset..offset + raw.len()].contains(&true);
        offset += raw.len();
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let lower = s.to_lowercase();
        history |= matches!(lower.as_str(), "references" | "bibliography")
            || s == "--"
            || lower.starts_with("-----original message")
            || lower.starts_with("---------- forwarded message")
            || (lower.starts_with("on ") && lower.ends_with(" wrote:"));
        let fence = s.starts_with("~~~") || s.starts_with("```");
        if fence {
            fenced = !fenced;
        }
        if history || fence || fenced || s.starts_with('>') {
            p.excluded += 1;
            continue;
        }
        let quote = s.contains(['"', '“', '”', '«', '»']);
        let inside = quoted;
        if s.matches(['"', '“', '”', '«', '»']).count() % 2 == 1 {
            quoted = !quoted;
        }
        if locked
            || quote
            || inside
            || ["rq", "sq", "main rq", "references", "bibliography"]
                .iter()
                .any(|k| {
                    lower
                        .strip_prefix(k)
                        .is_some_and(|tail| !tail.starts_with(char::is_alphabetic))
                })
            || s.contains("et al.")
        {
            p.excluded += 1;
            continue;
        }
        let mut words = Vec::new();
        for token in lower.split_whitespace() {
            let word = token.trim_matches(|c: char| !c.is_alphanumeric());
            if !word.is_empty() {
                words.push(word.to_owned());
            }
            if token.ends_with(['.', '?', '!', '。', '！', '？'])
                && !matches!(
                    token,
                    "dr." | "mr." | "ms." | "mrs." | "prof." | "e.g." | "i.e." | "vs."
                )
            {
                p.sentence(line, &words);
                words.clear();
            }
        }
        p.sentence(line, &words);
    }
    if p.sentences == 0 {
        return Err("No editable prose found. Leave the text unchanged.");
    }
    Ok(p)
}

// Total variation overlap for word usage and 1-D Wasserstein distance for sentence lengths.
fn compare(a: &Profile, b: &Profile) -> Value {
    let (n, m) = (
        a.counts.values().sum::<usize>(),
        b.counts.values().sum::<usize>(),
    );
    let overlap: f64 = a
        .counts
        .iter()
        .map(|(w, c)| {
            (*c as f64 / n.max(1) as f64)
                .min(*b.counts.get(w).unwrap_or(&0) as f64 / m.max(1) as f64)
        })
        .sum();
    let (mut delta, mut gap) = (0., 0.);
    for i in 1..=*a.lengths.keys().chain(b.lengths.keys()).max().unwrap_or(&0) {
        delta += *a.lengths.get(&i).unwrap_or(&0) as f64 / a.sentences as f64
            - *b.lengths.get(&i).unwrap_or(&0) as f64 / b.sentences as f64;
        gap += delta.abs();
    }
    json!({"sample":b.summary(),"function_word_overlap_percent":(n>=10 && m>=10).then(|| (overlap*1000.).round()/10.),
        "sentence_length_gap_words":(gap*10.).round()/10.,
        "small_sample":a.sentences.min(b.sentences)<10 || n.min(m)<30})
}

pub fn review(args: Args) -> Result<Value, &'static str> {
    if args.protected.len() > 32
        || args.protected.iter().any(|s| s.trim().is_empty())
        || args.protected.iter().map(String::len).sum::<usize>() > 65536
    {
        return Err("Supply up to 32 non-empty protected passages totalling at most 64 KiB.");
    }
    let p = analyse(&args.text, &args.protected)?;
    let mut report = p.summary();
    if let Some(sample) = args.sample {
        report["comparison"] = compare(&p, &analyse(&sample, &[])?);
    }
    report["suggestions"] = Value::Array(p.tips);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(text: &str) -> Args {
        Args {
            text: text.into(),
            sample: None,
            protected: vec![],
        }
    }
    #[test]
    fn compares_a_revision_without_echoing_content() {
        let before = review(args(
            "Hi Jo,\nI hope this email finds you well.\nI am writing to ask about order 427.",
        ))
        .unwrap();
        assert_eq!(before["suggestions"][0]["line"], 2);
        assert_eq!(before["suggestions"][1]["line"], 3);
        assert!(!before.to_string().contains("427"));
        let after = review(args("Hi Jo,\nCould you check order 427 by Friday?")).unwrap();
        assert_eq!(after["suggestions"], json!([]));
    }
    #[test]
    fn ignores_replies_quotes_references_and_locked_passages() {
        let mut a=args("Thanks, Zoë.\r\n> Kindly revert.\nMain RQ: I am writing to ask.\n“Please be advised that\nkindly revert.”\nAgreed:\nIn order to proceed.\nOn Tue, Lee wrote:\nI am writing to ask.");
        a.protected.push("Agreed:\nIn order to proceed.".into());
        let r = review(a).unwrap();
        assert_eq!(r["excluded_lines"], 8);
        assert_eq!(r["words"], 2);
        assert_eq!(r["suggestions"], json!([]));
        assert_eq!(
            review(args("Square one.\nReferences\nI am writing to ask.")).unwrap()["words"],
            2
        );
    }
    #[test]
    fn invalid_or_empty_input_is_rejected() {
        let mut a = args("Can you meet on Tuesday?");
        a.protected.push("Wednesday".into());
        assert!(review(a).is_err());
        assert!(review(args("  \n> old text")).is_err());
        assert!(review(args(&"x".repeat(65537))).is_err());
        assert!(serde_json::from_value::<Args>(json!({"text":"test","send":true})).is_err());
    }
    #[test]
    fn measures_overlap_and_rhythm_without_inventing_a_short_sample_score() {
        let mut a = args("We have a plan and we can send it to you in the morning.");
        a.sample = Some(a.text.clone());
        let r = review(a).unwrap();
        assert_eq!(r["comparison"]["function_word_overlap_percent"], 100.);
        assert_eq!(r["comparison"]["sentence_length_gap_words"], 0.);
        let mut a = args("Thanks Jo.");
        a.sample = Some("Thank you very much.".into());
        let r = review(a).unwrap();
        assert_eq!(r["comparison"]["small_sample"], true);
        assert!(r["comparison"]["function_word_overlap_percent"].is_null());
        assert_eq!(r["comparison"]["sentence_length_gap_words"], 2.);
    }
    #[test]
    fn repetitive_and_long_sentences_get_bounded_feedback() {
        let t = format!(
            "We can meet. We can call. We can talk.\n{}\n{}",
            "word ".repeat(31),
            "Kindly revert.\n".repeat(20)
        );
        let r = review(args(&t)).unwrap();
        assert_eq!(r["suggestions"][0]["line"], 1);
        assert_eq!(r["suggestions"][1]["line"], 2);
        assert_eq!(r["suggestions"].as_array().unwrap().len(), 10);
    }
}
