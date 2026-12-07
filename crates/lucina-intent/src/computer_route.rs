//! The owner's mail, her browser, and her computer: three routes, so Jev does
//! not treat them as one job.
//!
//! Mail he asks for without naming the computer or the browser is an email
//! action: `email.list` (`mail_list`), `email.read` (`mail_read`) or
//! `email.send` (`mail_send`). Those are LuciMail, the addresses on the desk.
//! Naming the browser ("in your browser", a public page) is `browser`. Naming
//! the computer or the sandbox, or a terminal, Android or checkout job, stays
//! `computer_task`.
//!
//! Asking her to read an Aarhus University site in her browser ("use your
//! browser on www.au.dk to find …", the AU Find fallback button) goes there
//! too, read-only, with the AU site rules.
//!
//! Speech-to-text slips are corrected by context first ("Explode outlook" is
//! "Explore Outlook"); the task carries the corrected text.
//!
//! Two things this route never does (LA-C077). A question about her OWN address or mailbox
//! ("what is your email?", "tjek din egen indbakke") is an identity question she answers in
//! words, not a job on his mail. And every instruction named here says how its accessibility
//! tools are reached — the `cua` server's `call_tool` with the desktop's space, the one name in
//! `lucina_computer_use` — because a call without it fails with "missing field `space`".
//!
//! The route fires on a request for his mail, never on the word "mail" alone (LA-C080, TURN-43):
//! a mail mention the turn rules out ("use your own computer (the desktop, not a mailbox) to take
//! a screenshot … do not open any mail") counts as no mail at all, and a mail word that nothing
//! asks about is not a job on the mailbox. Not clearly about his inbox means `None`, so the
//! message gets its normal chat answer: a turn that is not about his inbox does not read it.

use serde_json::{json, Value};

use crate::lang::ReplyLang;
use crate::re;

/// What the task is allowed to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Look only: nothing is sent, replied to, forwarded, deleted, moved or changed.
    ReadOnly,
    /// The owner also asked for something that writes (send, reply, forward,
    /// delete…): the task may only prepare it and must ask for his explicit OK.
    NeedsConfirmation,
    /// A job on her own desktop that is not his mail: install, run, open (his request, so it stays done).
    DesktopJob,
}

/// The mail account the request is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum App {
    Outlook,
    Gmail,
}

impl App {
    pub fn label(self) -> &'static str {
        match self {
            App::Outlook => "Outlook",
            App::Gmail => "Gmail",
        }
    }
}

/// The one sentence naming the Cua space. It is a macro because the instructions below are
/// `const`: they carry the marker (`lucina_computer_use::SPACE_MARKER`, spelled out because
/// `concat!` takes literals only) where the name goes, as a `const` cannot read the
/// environment, and `with_space` puts the desktop's real space in (LA-C077, TURN-40). Its
/// name is spelled nowhere in this crate.
#[macro_export]
macro_rules! cua_space_note {
    () => {
        concat!(
            "Those tools are reached through the `cua` MCP server's `call_tool`, which requires space=\"",
            "\u{27E6}space\u{27E7}",
            "\" (`list_spaces` shows it): a call without the space fails with \"missing field `space`\"."
        )
    };
}

/// Instruction text of this module with the desktop's real space in place of the marker.
pub fn with_space(text: &'static str) -> std::borrow::Cow<'static, str> {
    lucina_computer_use::with_space(text)
}

/// The sentence on its own, with the desktop's real space: for an instruction assembled at runtime.
pub fn space_note() -> std::borrow::Cow<'static, str> {
    with_space(cua_space_note!())
}

/// Appended to the corrected request (the Outlook account and the rules of the sandbox).
const READ_ONLY_SUFFIX: &str = concat!(
    "Use the Outlook (givi@au.dk) tab already open and signed in in your one Chromium window, through accessibility tools (get_window_state, click, type_text, press_key). ",
    cua_space_note!(),
    " Read only: do not send, reply, forward, delete, move, archive or change anything."
);

/// The same for a request that names Gmail (Google account) and not Outlook.
const READ_ONLY_SUFFIX_GMAIL: &str = concat!(
    "Use the Gmail (Google account) tab already open and signed in in your one Chromium window, through accessibility tools (get_window_state, click, type_text, press_key). ",
    cua_space_note!(),
    " Read only: do not send, reply, forward, delete, move, archive or change anything."
);

/// For a request that asks for something that writes: no send path exists, so it stays a draft.
const CONFIRM_SUFFIX: &str = concat!(
    "Use the Outlook (givi@au.dk) tab already open and signed in in your one Chromium window, through accessibility tools (get_window_state, click, type_text, press_key). ",
    cua_space_note!(),
    " Do not send, reply, forward, delete, move, archive or change anything now. If the request asks for one of these, only prepare it: describe exactly what you would do (or leave the text as an unsent draft), tell the owner, and ask for his explicit OK in your answer. Never click Send."
);

/// Added when the question is about mail already sent.
pub const SENT_HINT: &str = "For a question about sent mail, open the Sent folder (Sent Items, Posta inviata) first, and answer briefly with what you actually saw (yes or no).";

/// For an AU site in her browser (not the mail): the four AU sites, quoted text, no logins.
const AU_WEB_SUFFIX: &str = concat!(
    "Use your one Chromium window (a new tab with ctrl+t) through accessibility tools (get_window_state, click, type_text, press_key). ",
    cua_space_note!(),
    " Read only: stay on www.au.dk, mit.au.dk, brightspace.au.dk and pure.au.dk and links actually seen on their pages; quote the exact page text with its URL; stop at any login or credentials page and never type the owner's AU credentials."
);

/// For a public "who called" lookup in her browser: search pages and who-called sites, quoted, read only.
const CALLER_WEB_SUFFIX: &str = concat!(
    "Use your one Chromium window (a new tab with ctrl+t) through accessibility tools (get_window_state, click, type_text, press_key). ",
    cua_space_note!(),
    " Read only: search the web for each phone number (a search engine and public who-called pages such as tellows, hvemringer.dk or who-called sites); for each number quote the exact text you saw with its URL, or say nothing was found. Never call, text, report or rate the number, never sign in, and decline cookies and terms."
);

/// "who called from <number>" asked of her browser.
const CALLER_LOOKUP: &str = r"\b(?:who\s+(?:called|owns|is\s+calling)|caller\s+lookup|chi\s+(?:ha\s+chiamato|mi\s+ha\s+chiamato|è\s+il\s+numero)|hvem\s+(?:der\s+)?(?:ringede|har\s+ringet|ejer))\b";

/// Aarhus University's sites she may read.
const AU_SITE: &str = r"\b(?:www|mit|brightspace|pure)\.au\.dk\b";

const REMINDER: &str = r"\b(?:remind me|set a reminder|reminders?|ricordami|promemoria|avvisami|mi ricordi|minde mig|p[åa]mind\w*)\b";

/// Mail apps and mailboxes that mean the owner's mail whatever else is said.
const MAIL_STRONG: &str = r"\b(?:out[\s-]?look|g[\s-]?mail|google mail|inbox|mailbox|posta (?:in arrivo|inviata|elettronica)|sent (?:items|folder|mail)|outlook sent|indbakke)\b";

/// Words that are mail only when her computer is named too ("posta" is also the post office).
const MAIL_WEAK: &str = r"\b(?:e-?mails?|mails?|posta|post\s?kasse)\b";

/// A word that rules the mail out from in front of it: the turn names something else than his
/// mailbox, or forbids touching it ("the desktop, not a mailbox", "do not open any mail", "uden
/// at åbne Outlook", "senza aprire la posta"). A bare "no" is not here — MAIL_DENIAL_NEAR.
const MAIL_DENIAL: &str = r"\b(?:not|never|without|needn'?t|need not|don'?t|dont|doesn'?t|does'?n'?t|didn'?t|won'?t|can'?t|cannot|avoid\w*|skip\w*|ignore\w*|instead of|rather than|non|senza|niente|nulla|mai|evita|ignora|invece di|i stedet for|ikke|ingen|uden|undg[åa])\b";

/// "no mail involved": a bare "no" rules out only the mail word it is attached to, so that
/// "no I mean check my inbox" — speech-to-text drops the comma — stays a request.
const MAIL_DENIAL_NEAR: &str = r"\b(?:no|none|nessun\w*)\s+(?:(?:a|an|the|his|her|its|their|your|my|any|new|unread|recent|other|real)\s+)*$";

/// A contrast ends a denial's reach: "not the inbox but my mail" asks about the mail.
const MAIL_CONTRAST: &str = r"\b(?:but|however|men|ma)\b";

/// The clause ends: a denial reaches only the mail words of its own clause.
const CLAUSE_ENDS: &str = ".!?;:,\n\r\t()[]";

/// [`MAIL_STRONG`] and [`MAIL_WEAK`] as one pattern: every word a denial can cancel.
fn mail_mention() -> &'static crate::jsre::Re {
    static MENTION: std::sync::OnceLock<crate::jsre::Re> = std::sync::OnceLock::new();
    MENTION.get_or_init(|| crate::jsre::Re::new(&format!("(?:{MAIL_STRONG})|(?:{MAIL_WEAK})"), "i"))
}

/// The mail words the message actually asks about: the text with every mention a denial stands in
/// front of blanked. A clause that asks a question keeps them — "can you not check his inbox?" is
/// still a request for it (LA-C080, TURN-43).
fn mail_asked(text: &str) -> std::borrow::Cow<'_, str> {
    let mention = mail_mention();
    if !mention.test(text) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut start = 0usize;
    for (i, c) in text.char_indices() {
        if !CLAUSE_ENDS.contains(c) {
            continue;
        }
        write_clause(&mut out, &text[start..i], c == '?', mention);
        out.push(c);
        start = i + c.len_utf8();
    }
    write_clause(&mut out, &text[start..], false, mention);
    std::borrow::Cow::Owned(out)
}

/// One clause copied out, with every mail mention a denial stands in front of turned into spaces.
fn write_clause(out: &mut String, body: &str, asks: bool, mention: &crate::jsre::Re) {
    if asks {
        out.push_str(body);
        return;
    }
    let denial = re!(MAIL_DENIAL, "i");
    let near = re!(MAIL_DENIAL_NEAR, "i");
    let mut last = 0usize;
    let mut pos = 0usize;
    while let Some((a, b, _)) = mention.find(&body[pos..]) {
        let (s, e) = (pos + a, pos + b);
        out.push_str(&body[last..s]);
        // The denial only counts when nothing contradicts it between it and the mail word.
        let head = governed(&body[..s]);
        if denial.test(head) || near.test(head) {
            out.push_str(&" ".repeat(e - s));
        } else {
            out.push_str(&body[s..e]);
        }
        last = e;
        pos = e;
    }
    out.push_str(&body[last..]);
}

/// The part of a clause a denial in it still governs: nothing behind a contrast.
fn governed(head: &str) -> &str {
    match re!(MAIL_CONTRAST, "i").find(head) {
        Some((_, e, _)) => &head[e..],
        None => head,
    }
}

/// Her own computer.
const COMPUTER: &str = r"(?:\bsandbox\b|\blucina-workspace\b|\bchromium\b|\b(?:your|ur)\s+(?:own\s+)?(?:computer|pc|desktop|browser|machine|workspace|laptop)\b|\b(?:in|on|from|via|using|with|inside)\s+(?:the\s+)?(?:computer|desktop|browser)\s+(?:of\s+)?(?:yours|lucina)\b|\b(?:tuo|tua|tuoi|tue)\s+(?:computer|pc|desktop|browser|sandbox|macchina)\b|\b(?:nel|sul|dal|col)\s+tuo\s+(?:computer|pc|desktop|browser)\b|\b(?:din|dit)\s+(?:egen\s+)?(?:computer|pc|browser|sandbox)\b)";

/// A job for her desktop, with her computer named ("on your pc sandbox install the steam deb").
const DESKTOP_JOB: &str = r"\b(?:install\w*|uninstall\w*|run|execute|launch|download\w*|update|upgrade|terminal|shell|apt|dpkg|sudo|\.?deb|installa\w*|disinstalla\w*|scarica\w*|esegui|avvia|lancia|install[ée]r\w*|k[øo]r|hent)\b";

/// Added to a desktop job: what she can really do there.
/// Added to a desktop job: what she can really do there. Which user she is, where her home is
/// and whether `sudo` asks for a password differ between her desktops, so the text tells her to
/// look rather than naming the container's.
const DESKTOP_SUFFIX: &str = concat!(
    "This is on your own Linux desktop, and it is the owner's own request, so do it and leave it done. Use what the job needs: the terminal (space_bash) runs commands on the desktop (whoami and echo $HOME say the user and the home folder; his downloads are in ~/Downloads); get_window_state, click and type_text work on any window. ",
    cua_space_note!(),
    " For a package: find the file or the name, install it with sudo apt-get install -y (if the desktop asks for a password you do not have, stop and say so), and check that it is really installed. Never install or launch Firefox or a second browser, and leave the signed-in Chromium sessions alone unless the job is about them. Answer briefly with what you actually ran and how it ended; if something blocks it, say exactly what."
);

/// Asking to look at the mailbox.
const LOOK: &str = r"\b(?:check\w*|explor\w*|open\w*|read\w*|look\w*|see|seen|peek\w*|brows\w*|scan\w*|view\w*|show\w*|find\w*|search\w*|list\w*|go to|visit\w*|review\w*|summari[sz]\w*|tell me|replied|answered|received|arrived|controlla\w*|guarda\w*|apri\w*|leggi\w*|legg\w*|esplora\w*|vedi|vedere|vedi\w*|cerca\w*|mostra\w*|dai un.occhiata|ricevut\w*|risposto|arrivat\w*|kontroller\w*|tjek\w*|[åa]bn\w*|kig\w*|l[æa]s\w*|find\w*)\b";

/// Something that writes to the mailbox.
const WRITE: &str = r"\b(?:send|reply|respond|forward|delete|archive|trash|move|mark as|invia\w*|inviare|manda\w*|spedisci|rispondi|rispondere|inoltra\w*|cancella\w*|elimina\w*|archivia\w*|sposta\w*|svar\w*|slet\w*|videresend\w*)\b";

/// "has Giuseppe already sent an email …", "ho già mandato la mail a …".
const OWNER_SENT: &str = r"(?:\b(?:has|have|had|did|does)\s+(?:giuseppe|givi|he|i|we|the owner)\s+(?:already\s+|just\s+|really\s+|actually\s+|yet\s+)?(?:sent|send|written|emailed|mailed|replied)\b|\bho\s+(?:gi[àa]\s+)?(?:mandato|inviato|spedito|scritto)\s+(?:una\s+|l'|la\s+|quella\s+|quel\s+|un\s+)?(?:e-?mail|mail|posta)\b|\bgiuseppe\s+ha\s+(?:gi[àa]\s+)?(?:mandato|inviato|spedito|scritto)\b)";

/// "my inbox", "la mia posta", "my emails": the owner's own mail.
const MY_MAIL: &str = r"\b(?:my|giuseppe'?s|the owner'?s|la mia|le mie|mia|mie|miei|min|mine)\s+(?:new\s+|latest\s+|unread\s+|recent\s+)?(?:e-?mails?|mails?|posta|inbox|indbakke)\b";

/// A mailbox named as HERS: "your email address", "din egen indbakke", "la tua casella",
/// "which address is yours". `my`, `min` and `mia` are deliberately not here — those are the
/// owner's, and go to [`MY_MAIL`] (LA-C077, TURN-39).
const HER_MAIL: &str = r"\b(?:your|her|lucina'?s|din|dit|tua|tue|tuo|tuoi)\s+(?:own\s+|eget\s+|egen\s+)?(?:new\s+|latest\s+|unread\s+|recent\s+)?(?:e-?mail(?:adresse)?|mail(?:box|adresse)?|adressee?|address|inbox|indbakke|brevkasse|postkasse|posta|casella|indirizzo)\b|\b(?:e-?mail|mail|mailbox|inbox|indbakke|adresse|address|indirizzo|casella|posta)\b[^.?!?]{0,20}\b(?:yours|din|tua|propria)\b";

/// True when the message is about her own address or mailbox and not about his: it is an
/// identity question she answers in words, never a computer task on his mail (LA-C077).
pub fn about_her_own_mail(text: &str) -> bool {
    re!(HER_MAIL, "i").test(text)
        && !re!(MY_MAIL, "i").test(text)
        && !re!(OWNER_SENT, "i").test(text)
        && !re!(r"\b(?:giuseppe|givi@au\.dk)\b", "i").test(text)
}

/// The speech-to-text slips seen on the owner's phone, corrected by context.
pub fn fix_stt(text: &str) -> String {
    let mut out = text.to_owned();
    // "Explode / exploit / explorer Outlook" is "Explore Outlook".
    let verb = re!(
        r"\b(?:explode|exploded|exploit|exploits|explorer|exploring|explores|expo|explorar|explora)\b(?=\s+(?:the\s+|my\s+|giuseppe'?s\s+)?(?:out[\s-]?look|g[\s-]?mail|google\s+mail|inbox|mailbox))",
        "i"
    );
    if let Some((a, b, found)) = verb.find(&out) {
        let rep = if found.chars().next().is_some_and(char::is_uppercase) {
            "Explore"
        } else {
            "explore"
        };
        out = format!("{}{}{}", &out[..a], rep, &out[b..]);
    }
    // "out look" is "Outlook" when the sentence is about mail or her computer.
    if re!(
        r"\b(?:sandbox|computer|browser|chromium|inbox|e-?mails?|sent|check|open|explore|your|tuo|tua|nel|sul)\b",
        "i"
    )
    .test(&out)
    {
        out = re!(r"\bout[\s-]?look\b", "i").replace_all(&out, "Outlook");
        out = re!(r"\bg[\s-]?mail\b", "i").replace_all(&out, "Gmail");
    }
    out
}

/// The AU site a browser request names (`www.au.dk`), when it is not about the mail.
fn au_site(text: &str) -> Option<String> {
    if re!(MAIL_STRONG, "i").test(&mail_asked(text)) {
        return None;
    }
    re!(AU_SITE, "i")
        .find(text)
        .map(|(_, _, site)| site.to_ascii_lowercase())
}

/// A who-called lookup of phone numbers in her browser (not about the mail).
fn caller_lookup(text: &str) -> bool {
    re!(COMPUTER, "i").test(text)
        && re!(CALLER_LOOKUP, "i").test(text)
        && re!(LOOK, "i").test(text)
        && re!(r"\d[\d ]{6,}\d", "").test(text)
        && !re!(MAIL_STRONG, "i").test(&mail_asked(text))
}

fn app_of(text: &str) -> App {
    let asked = mail_asked(text);
    if re!(r"\b(?:g[\s-]?mail|google mail)\b", "i").test(&asked)
        && !re!(r"\bout[\s-]?look\b", "i").test(&asked)
    {
        App::Gmail
    } else {
        App::Outlook
    }
}

/// Does this message belong on her computer, and with what limits? `None`
/// when it is not about the owner's mail on her computer. The text may be the
/// raw speech-to-text; it is corrected first.
pub fn classify(text: &str) -> Option<Mode> {
    let t = fix_stt(text);
    let t = t.as_str();
    if re!(REMINDER, "i").test(t) {
        return None;
    }
    // "what is your email address?", "tjek din egen indbakke": about her, not his mail (TURN-39).
    if about_her_own_mail(t) {
        return None;
    }
    // A plugin question that forbids the send ("feasibility check only; do not send") is not a
    // job on the computer. The coding agent hears it instead.
    if declines_the_computer(t) {
        return None;
    }
    // The route fires on a request for HIS mail, not on the word "mail": a mail word the turn
    // rules out ("the desktop, not a mailbox", "do not open any mail") is no mail word at all,
    // and a mail word that nothing asks about is not a job on the mailbox either (LA-C080).
    let asked = mail_asked(t);
    let asked: &str = &asked;
    let strong = re!(MAIL_STRONG, "i").test(asked);
    let weak = re!(MAIL_WEAK, "i").test(asked);
    let computer = re!(COMPUTER, "i").test(t);
    let look = re!(LOOK, "i").test(t);
    let write = re!(WRITE, "i").test(t);
    let routed = (computer && (strong || weak) && (look || write))
        || (strong && look)
        || (re!(OWNER_SENT, "i").test(t) && (strong || weak))
        || (re!(MY_MAIL, "i").test(asked) && look)
        || (computer && re!(AU_SITE, "i").test(asked) && look)
        || caller_lookup(t);
    if !routed {
        return (computer && re!(DESKTOP_JOB, "i").test(t)).then_some(Mode::DesktopJob);
    }
    Some(if write {
        Mode::NeedsConfirmation
    } else {
        Mode::ReadOnly
    })
}

/// True when [`classify`] routes the message to her computer, and it is not mail
/// and not a browser page.
pub fn wants_computer(text: &str) -> bool {
    email_action(text).is_none() && !wants_browser(text) && classify(text).is_some()
}

/// One letter spelled out in the message: who it is from, who it goes to, the subject and the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposedSend {
    pub from: String,
    pub to: String,
    pub subject: String,
    pub body: String,
}

/// A send the caller wrote out in full. "Do not send anything else" and "do not start a browser"
/// in the same message do not cancel it: those forbid a second letter and the computer.
pub fn composed_send(text: &str) -> Option<ComposedSend> {
    let from = capture(
        text,
        r"(?i)\bfrom\s+([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})",
    )?;
    let to = capture(
        text,
        r"(?i)\bto\s+([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})",
    )?;
    let subject = capture(text, r"(?i)\bsubject:\s*(.+?)(?:\.\s*body:|\s+body:)")?;
    let body = capture(
        text,
        r"(?is)\bbody:\s*(.+?)(?:\s+No CC\b|\s+Use native\b|\s+If this\b|$)",
    )?;
    let subject = subject.trim().trim_end_matches('.').trim().to_string();
    let body = body.trim().trim_end_matches('.').trim().to_string();
    if subject.is_empty() || body.is_empty() {
        return None;
    }
    let orders_it = re!(
        r"(?i)\b(?:send exactly|send once|send it|please send|mail_send)\b|\bsend\b",
        "i"
    )
    .test(text);
    if !orders_it {
        return None;
    }
    Some(ComposedSend {
        from,
        to,
        subject,
        body,
    })
}

fn capture(text: &str, pattern: &str) -> Option<String> {
    let re = crate::jsre::Re::try_new(pattern, "").ok()?;
    let caps = re.exec(text)?;
    Some(caps.get(1)?.as_str().to_string())
}

/// What Lucina tells an agent on the Lucina MCP. The same words are in the plugin
/// instructions and in her mail capability, so the agent and she do not disagree.
pub const MAIL_AGENT_HOW_TO: &str = "To send the owner's email from the Lucina MCP, call mail_send. account is the From address (mail_accounts lists the addresses and which ones have mail_send), to is the recipient, subject is one line, and text is the message. Send only when the owner asked. Do not send by asking Lucina in chat, and do not open a browser or the computer. A question that only says not to send is not a send. If ask_lucina already contains From, To, Subject and Body, that one letter is sent through mail_send. A question about whether an address is signed in is mail_accounts.";

/// Mail through LuciMail, when he did not ask for the computer or the browser.
/// `email.list` is `mail_list`, `email.read` is `mail_read`, `email.send` is `mail_send`.
pub fn email_action(text: &str) -> Option<&'static str> {
    if composed_send(text).is_some() {
        return Some("email.send");
    }
    if mail_status_question(text) {
        return Some("email.accounts");
    }
    if declines_the_computer(text) {
        return None;
    }
    let t = fix_stt(text);
    if re!(REMINDER, "i").test(&t)
        || names_computer(&t)
        || names_browser(&t)
        || about_her_own_mail(&t)
    {
        return None;
    }
    if send_order(&t) {
        return Some("email.send");
    }
    // The same mail looks the computer route used to take, when he did not name a machine.
    classify(&t)?;
    if list_request(&t) {
        Some("email.list")
    } else {
        Some("email.read")
    }
}

/// A page in her Chromium, not a mailbox tool and not a terminal job.
pub fn wants_browser(text: &str) -> bool {
    if declines_the_computer(text) || email_action(text).is_some() {
        return false;
    }
    let t = fix_stt(text);
    if !names_browser(&t) {
        return false;
    }
    !matches!(classify(&t), None | Some(Mode::DesktopJob))
}

fn names_computer(text: &str) -> bool {
    re!(
        r"\b(?:sandbox|lucina-workspace|(?:your|ur|tuo|tua|din|dit)\s+(?:own\s+)?(?:computer|pc|desktop|machine|workspace|laptop)|på din computer|nel tuo computer|sul tuo (?:pc|computer))\b",
        "i"
    )
    .test(text)
}

fn names_browser(text: &str) -> bool {
    let mention = re!(r"\b(?:browser|chromium)\b", "i");
    if !mention.test(text) {
        return false;
    }
    // "not a browser" and "do not start a browser" are refusals, not a request.
    let denied = re!(
        r"\b(?:not|never|no|without|don'?t|dont|do not)\b(?:\s+\w+){0,6}\s+\b(?:browser|chromium)\b",
        "i"
    )
    .replace_all(text, " ");
    mention.test(&denied)
}

/// "Is this address signed in?" / mail_accounts. Not a send and not a browser job.
pub fn mail_status_question(text: &str) -> bool {
    re!(r"\b(?:signed in|mail_accounts)\b", "i").test(text) && !composed_send(text).is_some()
}

#[allow(dead_code)] // kept for the mail-word check the computer route used to call
fn mail_request(text: &str) -> bool {
    let strong = re!(MAIL_STRONG, "i").test(text);
    let weak = re!(MAIL_WEAK, "i").test(text);
    let look = re!(LOOK, "i").test(text);
    let sent = re!(OWNER_SENT, "i").test(text);
    let mine = re!(MY_MAIL, "i").test(text) && look;
    (strong && (look || sent)) || mine || (weak && (look || sent)) || send_order(text)
}

fn list_request(text: &str) -> bool {
    re!(
        r"\b(?:inbox|indbakke|posta in arrivo|newest|latest messages|list)\b",
        "i"
    )
    .test(text)
        && !re!(r"\b(?:sent|inviata|sendt)\b", "i").test(text)
}

fn send_order(text: &str) -> bool {
    re!(
        r"\b(?:send|invia|manda|reply|rispondi|forward|inoltra)\b",
        "i"
    )
    .test(text)
        && (re!(MAIL_STRONG, "i").test(text) || re!(MAIL_WEAK, "i").test(text))
        && !re!(r"\b(?:has|have|had|did|does|ho|ha|già|already)\b", "i").test(text)
}

/// The caller forbids the action, or is only asking whether it exists. That is not a computer job.
pub fn declines_the_computer(text: &str) -> bool {
    re!(
        r"\b(?:do not send|don't send|dont send|do not make changes|don't make changes|dont make changes|feasibility check|consult only)\b",
        "i"
    )
    .test(text)
}

/// "What tools do you have?", "its cua check all the tools": a question for her real list, not for chat.
pub fn asks_for_her_tools(text: &str) -> bool {
    let t = text.trim();
    t.chars().count() <= 200
        && re!(r"\b(?:tools?|toolset|strumenti|v[æa]rkt[øo]j\w*)\b", "i").test(t)
        && (re!(r"\bcua\b", "i").test(t)
            || re!(COMPUTER, "i").test(t)
            || re!(
                r"\b(?:do|can)\s+you\s+have\b|\byou\s+have\b|\byour\s+(?:own\s+)?tools?\b|\ball\s+(?:the\s+|your\s+)?tools?\b|\bi\s+tuoi\s+strumenti\b|\bdine\s+v[æa]rkt[øo]j\w*\b",
                "i"
            )
            .test(t))
}

/// The task for the computer-use engine: the corrected request plus the rules.
pub fn task_text(text: &str, mode: Mode) -> String {
    let fixed = fix_stt(text);
    let fixed = fixed.trim();
    if mode == Mode::DesktopJob {
        return format!("{fixed}\n\n{}", with_space(DESKTOP_SUFFIX));
    }
    if mode == Mode::ReadOnly && au_site(fixed).is_some() {
        return format!("{fixed}\n\n{}", with_space(AU_WEB_SUFFIX));
    }
    if mode == Mode::ReadOnly && caller_lookup(fixed) {
        return format!("{fixed}\n\n{}", with_space(CALLER_WEB_SUFFIX));
    }
    let app = app_of(fixed);
    let suffix = match (mode, app) {
        (Mode::DesktopJob, _) => DESKTOP_SUFFIX,
        (Mode::NeedsConfirmation, _) => CONFIRM_SUFFIX,
        (Mode::ReadOnly, App::Outlook) => READ_ONLY_SUFFIX,
        (Mode::ReadOnly, App::Gmail) => READ_ONLY_SUFFIX_GMAIL,
    };
    let suffix = with_space(suffix);
    let sent = re!(
        r"\b(?:sent|send|sending)\b|posta inviata|inviat|mandat|spedit",
        "i"
    )
    .test(fixed)
        && mode == Mode::ReadOnly;
    if sent {
        format!("{fixed}\n\n{suffix} {SENT_HINT}")
    } else {
        format!("{fixed}\n\n{suffix}")
    }
}

/// The acknowledgement, in the owner's reply language (English or Danish).
pub fn ack(lang: ReplyLang, app: App, mode: Mode) -> String {
    let a = app.label();
    match (lang, mode) {
        (ReplyLang::Da, Mode::DesktopJob) => "Ok, det gør jeg på min computer nu.".to_owned(),
        (_, Mode::DesktopJob) => "On it: I'm doing this on my computer now.".to_owned(),
        (ReplyLang::Da, Mode::ReadOnly) => {
            format!("Ok, jeg åbner {a} på min computer og kigger — kun læsning.")
        }
        (ReplyLang::Da, Mode::NeedsConfirmation) => format!(
            "Ok, jeg åbner {a} på min computer: jeg laver højst et udkast og sender intet uden dit ok."
        ),
        (_, Mode::ReadOnly) => {
            format!("Ok, I'm opening {a} on my computer and having a look — read-only.")
        }
        (_, Mode::NeedsConfirmation) => format!(
            "Ok, I'm opening {a} on my computer: at most I'll prepare a draft, nothing is sent without your OK."
        ),
    }
}

/// The reply language for these requests (English or Danish): the words of the
/// requests first, then the detectors. An Italian cue is answered in English.
fn lang_of(text: &str) -> ReplyLang {
    if re!(r"\b(?:controlla\w*|guarda\w*|apri\w*|leggi|esplora\w*|vedi|dai un.occhiata|nel tuo|sul tuo|il tuo|la tua|mia posta|ho gi[àa]|posta inviata|posta in arrivo)\b", "i").test(text) {
        return ReplyLang::En;
    }
    if re!(
        r"\b(?:tjek\w*|[åa]bn\w*|kig\w*|din computer|min indbakke|indbakke|har giuseppe)\b|[æøå]",
        "i"
    )
    .test(text)
    {
        return ReplyLang::Da;
    }
    crate::lang::detect(text)
        .map(|l| l.reply())
        .unwrap_or_else(|| ReplyLang::from_code(crate::tasks::guess_lang(text)))
}

/// The plan for a message: an email action, a browser page, or `computer_task`.
pub fn plan(text: &str) -> Option<Value> {
    if let Some(action) = email_action(text) {
        let tool = match action {
            "email.list" => "mail_list",
            "email.read" => "mail_read",
            "email.send" => "mail_send",
            _ => "mail_list",
        };
        return Some(json!({ "action": action, "tool": tool }));
    }
    let mode = classify(text)?;
    let fixed = fix_stt(text);
    let lang = lang_of(&fixed);
    let ack = match au_site(&fixed).filter(|_| mode == Mode::ReadOnly) {
        Some(site) => match lang {
            ReplyLang::Da => {
                format!("Ok, jeg åbner {site} på min computer og kigger — kun læsning.")
            }
            ReplyLang::En => {
                format!("Ok, I'm opening {site} on my computer and having a look — read-only.")
            }
        },
        None if mode == Mode::ReadOnly && caller_lookup(&fixed) => match lang {
            ReplyLang::Da => {
                "Ok, jeg slår numrene op på nettet fra min computer — kun læsning, med kilder."
                    .to_owned()
            }
            ReplyLang::En => {
                "Ok, I'm looking these numbers up on the web from my computer — read-only, with sources."
                    .to_owned()
            }
        },
        None => ack(lang, app_of(&fixed), mode),
    };
    Some(json!({
        "action": if wants_browser(text) { "browser" } else { "computer_task" },
        "task": task_text(text, mode),
        "ack": ack,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10:59, ios: speech-to-text for "Explore Outlook in your sandbox".
    const EXPLODE: &str = "Explode outlook in your sandbox";
    /// 07:32, mcp:www.
    const MCP_CHECK: &str = "Quick check only: has Giuseppe already SENT an email this morning (28 Oct 2026) from givi@au.dk to Marianne/Arkaitz about CRAFT self-assessment / \"Ecosystem self assessment-tool for replication\"? If you can see Outlook Sent or notes, say yes/no. If you cannot check, say cannot check. One short answer.";

    #[test]
    fn a_question_that_forbids_the_send_is_not_a_computer_job() {
        let q = "He approved the draft and said to send it. This is a feasibility check only; do not send. Is there a supported action, or must he open Lucina himself?";
        assert!(declines_the_computer(q));
        assert!(classify(q).is_none(), "{q}");
        assert!(composed_send(q).is_none());
        assert_eq!(email_action(MCP_CHECK), Some("email.read"));
        assert!(!wants_computer(MCP_CHECK));
        assert!(!declines_the_computer(MCP_CHECK));
    }

    /// 2 Nov 2026, web: she answered from casual chat that she had no terminal, and no way to list her tools.
    #[test]
    fn a_job_on_her_computer_goes_there_and_she_can_list_her_tools() {
        let p = plan("on your pc sandbox install the steam deb").unwrap();
        assert_eq!(p["action"], "computer_task");
        let task = p["task"].as_str().unwrap();
        assert!(
            task.starts_with("on your pc sandbox install the steam deb"),
            "{task}"
        );
        // Her desktop's user, home folder and sudo are not the same on every computer she has:
        // the task sends her to look, and says what to do when sudo wants a password.
        assert!(task.contains("whoami and echo $HOME"), "{task}");
        assert!(
            task.contains("if the desktop asks for a password you do not have, stop"),
            "{task}"
        );
        assert_eq!(p["ack"], "On it: I'm doing this on my computer now.");
        for t in [
            "run df -h in your terminal on your computer",
            "installa steam sul tuo pc",
            "kør denne kommando på din computer",
        ] {
            assert_eq!(classify(t), Some(Mode::DesktopJob), "{t}");
        }
        // Not jobs: no computer named, a question about it, or the mail routes.
        for t in [
            "install steam on my pc",
            "how do I run this",
            "what is your computer?",
            "is your sandbox ok?",
            "remind me to run the install on your pc tomorrow",
        ] {
            assert_eq!(classify(t), None, "{t}");
        }
        assert_eq!(
            classify("check my outlook on your computer"),
            Some(Mode::ReadOnly)
        );

        for t in [
            "its cua check all the tools",
            "what tools do you have?",
            "list your tools",
            "which tools are on your computer",
        ] {
            assert!(asks_for_her_tools(t), "{t}");
        }
        for t in [
            "what tools do I need for a bike?",
            "toolbox",
            "the tools are in the garage",
        ] {
            assert!(!asks_for_her_tools(t), "{t}");
        }
    }

    #[test]
    fn stt_slips_are_corrected_by_context() {
        assert_eq!(fix_stt(EXPLODE), "Explore Outlook in your sandbox");
        assert_eq!(
            fix_stt("exploit my inbox in your browser"),
            "explore my inbox in your browser"
        );
        assert_eq!(
            fix_stt("Explorer the out look in your sandbox"),
            "Explore the Outlook in your sandbox"
        );
        assert_eq!(
            fix_stt("check g mail on your computer"),
            "check Gmail on your computer"
        );
        // Not about mail: left alone.
        assert_eq!(
            fix_stt("the exploit in that game is fun"),
            "the exploit in that game is fun"
        );
        assert_eq!(
            fix_stt("the economic out look is bad"),
            "the economic out look is bad"
        );
    }

    #[test]
    fn the_real_turns_route_to_the_computer() {
        assert_eq!(classify(EXPLODE), Some(Mode::ReadOnly));
        assert_eq!(classify(MCP_CHECK), Some(Mode::ReadOnly));
        for t in [
            "Explore Outlook in your sandbox",
            "apri la mia posta nel tuo computer",
            "look at the inbox in your sandbox",
            "tjek Outlook på din computer",
        ] {
            assert!(wants_computer(t), "{t}");
            assert!(email_action(t).is_none(), "{t}");
        }
    }

    #[test]
    fn mail_without_the_computer_is_an_email_action() {
        assert_eq!(email_action("check Outlook"), Some("email.read"));
        assert_eq!(email_action("can you see Outlook Sent"), Some("email.read"));
        assert_eq!(
            email_action("has Giuseppe sent an email to Marianne?"),
            Some("email.read")
        );
        assert_eq!(email_action("kig i min indbakke"), Some("email.list"));
        assert_eq!(
            email_action("send an email to Marianne from Outlook"),
            Some("email.send")
        );
        let test = "Giuseppe asked me to use LuciMail. Send exactly once: From mylucina20@gmail.com, To vitologiuseppe17@gmail.com, Subject: Test fra LuciMail. Body: Dette er en test af afsendelse fra LuciMail. No CC. Use native LuciMail only. If this connection is consult-only, say so and do not start a browser; do not send anything else.";
        assert!(declines_the_computer(test));
        let letter = composed_send(test).unwrap();
        assert_eq!(letter.from, "mylucina20@gmail.com");
        assert_eq!(letter.to, "vitologiuseppe17@gmail.com");
        assert_eq!(letter.subject, "Test fra LuciMail");
        assert_eq!(letter.body, "Dette er en test af afsendelse fra LuciMail");
        assert_eq!(email_action(test), Some("email.send"));
        let ikea = "Please send exactly once via native LuciMail, from gvitolocs@gmail.com to burim.kurosi@ingka.ikea.com. Do not send a duplicate. Do not start a browser. Subject: IKEA Aarhus replenishment role (379170). Body: Hi Burim,\n\nI am interested in the role.\n";
        let ikea_letter = composed_send(ikea).expect("multiline body");
        assert_eq!(ikea_letter.from, "gvitolocs@gmail.com");
        assert_eq!(ikea_letter.to, "burim.kurosi@ingka.ikea.com");
        assert!(ikea_letter.body.contains("interested"));
        assert_eq!(email_action(ikea), Some("email.send"));
        let status = "Is gvitolocs@gmail.com currently signed in for mail_list and mail_send? Query mail_accounts. This is not a request for a browser, or a mail transmission.";
        assert!(!wants_browser(status), "{status}");
        assert_eq!(email_action(status), Some("email.accounts"));
        assert!(wants_browser(
            "Use your browser to search the web for who called from +45 70 40 52 05"
        ));
        assert_eq!(plan("check Outlook").unwrap()["tool"], "mail_read");
        assert!(email_action("write a good email to my boss").is_none());
    }

    #[test]
    fn a_named_browser_is_the_browser_action() {
        for t in [
            "controlla Outlook nel tuo browser",
            "open Gmail in your own browser",
        ] {
            assert!(wants_browser(t), "{t}");
            assert!(!wants_computer(t), "{t}");
            assert_eq!(plan(t).unwrap()["action"], "browser");
        }
    }

    #[test]
    fn other_messages_stay_where_they_were() {
        for t in [
            "have I sent the package to Marco yet?",
            "ho già mandato il pacco?",
            "Remind me to check Outlook at 5",
            "ricordami di controllare outlook domani",
            "I love Gmail's design",
            "write a good email to my boss",
            "vado alla posta a ritirare il pacco",
            "Laundry first, then the post office parcel, then shopping and home for Teresa",
            "open the sandbox",
            "what time is the meeting",
            "did you send the screenshot of the sandbox",
            "the economic outlook is bad",
        ] {
            assert_eq!(classify(t), None, "{t}");
        }
    }

    #[test]
    fn writes_are_never_read_only() {
        assert_eq!(
            classify("send an email to Marianne from Outlook in your sandbox"),
            Some(Mode::NeedsConfirmation)
        );
        assert_eq!(
            classify("rispondi a Marianne su Outlook"),
            None,
            "no look word and no computer: the planner decides"
        );
        assert_eq!(
            classify("check Outlook and reply to Marianne"),
            Some(Mode::NeedsConfirmation)
        );
        let t = task_text(
            "check Outlook and reply to Marianne",
            Mode::NeedsConfirmation,
        );
        assert!(t.contains("ask for his explicit OK"));
        assert!(t.contains("Never click Send."));
        assert!(!t.contains("Read only"));
    }

    #[test]
    fn plan_carries_the_corrected_task_and_the_ack() {
        let p = plan(EXPLODE).unwrap();
        assert_eq!(p["action"], "computer_task");
        let task = p["task"].as_str().unwrap();
        assert!(task.starts_with("Explore Outlook in your sandbox\n\n"));
        assert!(task.contains(with_space(READ_ONLY_SUFFIX).as_ref()));
        assert!(!task.to_lowercase().contains("explode"));
        assert_eq!(
            p["ack"],
            "Ok, I'm opening Outlook on my computer and having a look — read-only."
        );

        let p = plan(MCP_CHECK).unwrap();
        assert_eq!(p["action"], "email.read");
        assert_eq!(p["tool"], "mail_read");

        // An Italian message gets an English ack (one deterministic template).
        let p = plan("controlla Outlook nel tuo browser").unwrap();
        assert_eq!(
            p["ack"],
            "Ok, I'm opening Outlook on my computer and having a look — read-only."
        );
        let p = plan("tjek Outlook på din computer").unwrap();
        assert!(p["ack"]
            .as_str()
            .unwrap()
            .starts_with("Ok, jeg åbner Outlook"));
        let p = plan("open Gmail in your own browser").unwrap();
        assert!(p["task"]
            .as_str()
            .unwrap()
            .contains(with_space(READ_ONLY_SUFFIX_GMAIL).as_ref()));
        assert!(plan("ciao").is_none());
    }

    #[test]
    fn a_who_called_lookup_in_her_browser_is_read_only_with_sources() {
        let en = "Use your browser to search the web for who called from +45 70 40 52 05 and +357 94 095733.";
        assert_eq!(classify(en), Some(Mode::ReadOnly));
        let p = plan(en).unwrap();
        assert!(
            p["task"]
                .as_str()
                .unwrap()
                .ends_with(with_space(CALLER_WEB_SUFFIX).as_ref()),
            "{p}"
        );
        assert!(p["ack"].as_str().unwrap().contains("read-only"), "{p}");
        let it = "Usa il tuo browser per cercare sul web chi ha chiamato da +45 70 40 52 05.";
        assert_eq!(classify(it), Some(Mode::ReadOnly));
        // Italian input is answered in English, not Italian.
        assert!(plan(it).unwrap()["ack"]
            .as_str()
            .unwrap()
            .starts_with("Ok, I'm looking these numbers up"));
        let da = "Brug din browser og find hvem der har ringet fra 70 40 52 05.";
        assert_eq!(classify(da), Some(Mode::ReadOnly));
        // Not her browser, or no number: not routed here.
        assert!(classify("who called from +45 70 40 52 05?").is_none());
        assert!(classify("use your browser to find who called me yesterday").is_none());
    }

    /// 2026-12-01, sent over MCP: she opened his Outlook on the word "mailbox" and answered
    /// "Ok, I'm opening Outlook on my computer and having a look — read-only".
    const LA_SCREENSHOT: &str = "Read-only check from the lead agent LA: use your own computer (the desktop, not a mailbox) to take a screenshot and tell me in one sentence what you see on the screen. Do not click anything or open any mail.";

    /// TURN-43: a turn that is not about his inbox never reads his inbox. The route fired on the
    /// word "mail", not on a request for his mail: the question forms, the sample above and every
    /// negation of the mail — English, Danish, Italian — stay a normal chat answer.
    #[test]
    fn a_turn_that_is_not_about_his_inbox_never_reads_it() {
        for t in [
            LA_SCREENSHOT,
            "use your own computer to take a screenshot and tell me what you see",
            // the three questions
            "what is your email address?",
            "can you read your mailbox?",
            "which address is yours?",
            "hvad er din e-mailadresse?",
            "kan du læse din indbakke?",
            "hvilken adresse er din?",
            "qual è il tuo indirizzo email?",
            "puoi leggere la tua casella di posta?",
            "quale indirizzo è il tuo?",
            // the negations
            "do not open any mail",
            "not a mailbox",
            "without opening Outlook",
            "use your own computer (the desktop, not a mailbox) to see the screen",
            "use your computer to read the screen, no mail involved",
            "åbn ikke nogen mail",
            "ikke en indbakke",
            "uden at åbne Outlook",
            "brug din computer til skærmbilledet, ikke mailen",
            "non aprire nessuna mail",
            "non è una mailbox",
            "senza aprire Outlook",
            "usa il computer per lo screenshot, non la mail",
        ] {
            assert_eq!(classify(t), None, "{t}");
            assert!(plan(t).is_none(), "{t}");
        }
    }

    /// TURN-43: a mail word that is not the request is not a mail job; the desktop job wins.
    #[test]
    fn a_mail_word_that_is_not_the_request_does_not_open_the_mail() {
        for (t, want) in [
            (
                "run the terminal on your pc, my inbox can wait",
                Some(Mode::DesktopJob),
            ),
            (
                "install the deb on your computer, the mail from Amazon is unrelated",
                Some(Mode::DesktopJob),
            ),
            ("take a screenshot on your computer", None),
            ("what is on your screen right now", None),
        ] {
            assert_eq!(classify(t), want, "{t}");
        }
        // A request that really is about his mail still routes, next to a denial about something else.
        assert_eq!(
            classify("check my mail on your computer, do not reply to anyone"),
            Some(Mode::NeedsConfirmation)
        );
        assert_eq!(
            classify("open Outlook on your desktop, never send anything"),
            Some(Mode::NeedsConfirmation)
        );
        // A "no" that is not attached to the mail word, and a contrast, still ask for his mail
        // on the computer he named. A question that does not name a machine is an email action.
        for t in [
            "no I mean check my inbox on your computer",
            "not the inbox but my mail, look at it on your computer",
        ] {
            assert!(wants_computer(t), "{t}");
        }
        assert_eq!(
            email_action("can you not check his inbox?"),
            Some("email.list")
        );
    }

    /// His mail still routes: the computer when he names it, the browser when he names that,
    /// otherwise an email action.
    #[test]
    fn a_request_for_his_mail_still_routes() {
        for t in [
            "check my emails on your computer",
            "kontroller Outlook pa din computer",
            "tjek min indbakke på din computer",
        ] {
            assert!(wants_computer(t), "{t}");
        }
        assert!(wants_browser("controlla la mia posta nel tuo browser"));
        for t in [
            "has he sent an email to Marianne?",
            "has Giuseppe already sent an email to Arkaitz?",
            "explore Outlook",
            "check my mail",
            "EXPLORE OUTLOOK",
            "guarda se ci sono mail nella mia inbox",
        ] {
            assert!(email_action(t).is_some(), "{t}");
            assert!(!wants_computer(t), "{t}");
        }
        let p = plan(LA_SCREENSHOT);
        assert!(p.is_none(), "{p:?}");
    }

    /// TURN-39: a question about HER OWN address or mailbox is a question about her, never a
    /// job on his mail in her Chromium. English, Danish and Italian input alike.
    #[test]
    fn her_own_address_and_mailbox_are_never_a_computer_task() {
        for t in [
            "what is your email address?",
            "what is your email?",
            "which email address is yours?",
            "do you have your own mailbox?",
            "check your own mailbox",
            "open your inbox and read it",
            "dimmi la tua casella di posta",
            "controlla la tua mail",
            "qual è il tuo indirizzo email?",
            "hvad er din e-mailadresse?",
            "tjek din egen indbakke",
            "kan du læse din egen mail?",
        ] {
            assert_eq!(classify(t), None, "{t}");
            assert!(plan(t).is_none(), "{t}");
        }
    }

    /// His mail still routes, on the action that matches how he asked.
    #[test]
    fn his_mail_still_routes_exactly_as_before() {
        for t in [
            EXPLODE,
            "check my outlook on your computer",
            "tjek Outlook på din computer",
            "apri la mia posta nel tuo computer",
            "look at the inbox in your sandbox",
            "send an email to Marianne from Outlook in your sandbox",
        ] {
            assert!(wants_computer(t), "{t}");
        }
        assert!(wants_browser("open Gmail in your own browser"));
        assert_eq!(email_action(MCP_CHECK), Some("email.read"));
        assert_eq!(email_action("kig i min indbakke"), Some("email.list"));
        assert_eq!(
            email_action("guarda la posta inviata in outlook"),
            Some("email.read")
        );
        assert_eq!(
            email_action("check Outlook and reply to Marianne"),
            Some("email.send")
        );
    }

    /// TURN-40: the accessibility tools are not their own MCP tools. Every instruction she
    /// hands her desktop agent names the `call_tool` call and the space it requires: written
    /// with the marker, filled from the one place that knows her desktop.
    #[test]
    fn every_desktop_instruction_names_the_space() {
        let space = lucina_computer_use::SandboxId::Workspace.space();
        // The sentence is spelled with the marker `with_space` fills: if the two drift apart,
        // every instruction below still ends with the marker instead of the name.
        assert!(cua_space_note!().contains(lucina_computer_use::SPACE_MARKER));
        for (name, text) in [
            ("READ_ONLY_SUFFIX", READ_ONLY_SUFFIX),
            ("READ_ONLY_SUFFIX_GMAIL", READ_ONLY_SUFFIX_GMAIL),
            ("CONFIRM_SUFFIX", CONFIRM_SUFFIX),
            ("AU_WEB_SUFFIX", AU_WEB_SUFFIX),
            ("CALLER_WEB_SUFFIX", CALLER_WEB_SUFFIX),
            ("DESKTOP_SUFFIX", DESKTOP_SUFFIX),
        ] {
            let text = with_space(text);
            assert!(text.contains("get_window_state"), "{name} lost its tools");
            assert!(
                text.contains("call_tool"),
                "{name} does not name call_tool: {text}"
            );
            assert!(
                text.contains(space),
                "{name} does not name the space: {text}"
            );
            assert!(
                text.contains("list_spaces"),
                "{name} does not say list_spaces: {text}"
            );
            assert!(
                !text.contains(lucina_computer_use::SPACE_MARKER),
                "{name} kept the marker: {text}"
            );
        }
        for text in [
            task_text(EXPLODE, Mode::ReadOnly),
            task_text(MCP_CHECK, Mode::ReadOnly),
            task_text(
                "check Outlook and reply to Marianne",
                Mode::NeedsConfirmation,
            ),
            task_text("on your pc sandbox install the steam deb", Mode::DesktopJob),
        ] {
            assert!(text.contains(space), "{text}");
        }
    }

    #[test]
    fn an_au_site_in_her_browser_is_read_only_with_the_au_rules() {
        for text in [
            "Use your browser on www.au.dk to find \"Dennis Vittrup\" (staff pages only; quote the page text and its URL; stop at any login).",
            "Usa il tuo browser su www.au.dk per cercare \"Dennis Vittrup\" (solo pagine del personale; cita il testo della pagina e il suo URL; fermati a qualsiasi login).",
        ] {
            assert_eq!(classify(text), Some(Mode::ReadOnly), "{text}");
            let p = plan(text).unwrap();
            let task = p["task"].as_str().unwrap();
            assert!(
                task.ends_with(with_space(AU_WEB_SUFFIX).as_ref()),
                "{task}"
            );
            assert!(!task.contains("Outlook"), "{task}");
            assert!(p["ack"].as_str().unwrap().contains("www.au.dk"), "{p}");
        }
        assert!(classify("what is www.au.dk?").is_none());
        assert!(classify("find Dennis on www.au.dk").is_none());
    }
}
