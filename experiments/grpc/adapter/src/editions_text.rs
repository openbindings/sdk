//! Editions text, written as the proto2 text that parses to the same.
//!
//! protox-parse 0.10.0 reads proto2 and proto3 and stops at the word `edition`. What Editions
//! changed in the grammar is little, and [`rewrite`] undoes it token by token:
//!
//! | Editions | in the rewritten text |
//! | --- | --- |
//! | `edition = "2023";` | `syntax = "proto2";` |
//! | a field without a label | `optional` before it |
//! | `reserved name;` | `reserved "name";` |
//! | `export`, `local` before a message or enum (2024) | nothing, see [`Rewritten::visibility`] |
//! | `import option` (2024) | `import`, see [`Rewritten::option_imports`] |
//!
//! The rewritten text only goes through the parser. [`crate::proto_text`] puts back what it
//! cannot say, and [`Rewritten::source`] finds the place in the author's text. The words
//! Editions took away are refused here, since proto2 has them. All else is for the parser.
//!
//! The brackets of every text are bounded here as well: the reader of option values in
//! prost-reflect 0.16.5 calls itself for each.
use std::{borrow::Cow, iter::Peekable};

use crate::{
    descriptor::BUNDLED_POOL,
    editions::{EDITION_2023, EDITION_2024},
    error::Class,
};

/// Implementation bound on brackets inside brackets. protoc nests messages 31 deep at most.
const MAX_DEPTH: usize = 100;

/// A name to reserve where the author's has to wait.
const STAND_IN: &str = "\"reserved\"";

/// `google.protobuf.SymbolVisibility`.
const LOCAL: i32 = 1;
const EXPORT: i32 = 2;

/// A text protox-parse reads, and what it does not say of the author's.
#[derive(Debug, PartialEq)]
pub(crate) struct Rewritten<'a> {
    pub text: Cow<'a, str>,
    pub author: &'a str,
    pub edition: Option<i32>,
    /// Which of the file's imports are `import option`, counted from 0.
    pub option_imports: Vec<usize>,
    /// Where in `text` a `message` or `enum` stands that has a visibility, and which.
    pub visibility: Vec<(usize, i32)>,
    /// Where in `text` a stand-in is reserved for a name the parser refuses, and that name.
    /// protoc takes every string, and warns of those that can be no name.
    pub reserved: Vec<(usize, &'a str)>,
    changes: Vec<Change>,
}

/// `length` bytes at `at` in the rewritten text stand for `replaced` bytes at `source`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Change {
    at: usize,
    length: usize,
    source: usize,
    replaced: usize,
}

impl Rewritten<'_> {
    /// The place in the author's text of the byte `at` in the rewritten one.
    pub fn source(&self, at: usize) -> usize {
        match self.changes.partition_point(|change| change.at <= at) {
            0 => at,
            after => {
                let change = self.changes[after - 1];
                match (at - change.at).checked_sub(change.length) {
                    None => change.source,
                    Some(past) => change.source + change.replaced + past,
                }
            }
        }
    }
}

/// Why a text is refused, and the byte where.
#[derive(Debug, PartialEq)]
pub(crate) struct Refusal {
    /// `NotValid` where protoc refuses the text too.
    pub class: Class,
    pub at: usize,
    pub why: Cow<'static, str>,
}

fn refuse<T>(at: usize, why: impl Into<Cow<'static, str>>) -> Result<T, Refusal> {
    refuse_as(Class::NotValid, at, why)
}

fn refuse_as<T>(class: Class, at: usize, why: impl Into<Cow<'static, str>>) -> Result<T, Refusal> {
    Err(Refusal {
        class,
        at,
        why: why.into(),
    })
}

pub(crate) fn rewrite(text: &str) -> Result<Rewritten<'_>, Refusal> {
    check_tokens(text)?;
    let mut tokens = Tokens::new(text).peekable();
    let mut writer = Writer {
        text,
        written: 0,
        out: String::with_capacity(text.len() + text.len() / 8),
        changes: Vec::new(),
    };
    let edition = match tokens.next_if(|token| token.word == "edition") {
        Some(first) => {
            writer.replace(first, "syntax");
            Some(read_edition(&mut tokens, &mut writer)?)
        }
        None => None,
    };
    let (mut option_imports, mut visibility) = (Vec::new(), Vec::new());
    let mut reserved = Vec::new();
    let mut imports = 0;
    // For each open bracket, the block it opened, or `None` for one inside a statement.
    let mut open: Vec<Option<Block>> = Vec::new();
    // What a `{` opens in the current statement, if it is one of the language's blocks.
    let mut opens = None;
    let mut starts = true;
    // Whether the statement reserves names, or states extension ranges.
    let (mut names, mut ranges) = (false, false);
    let mut before = [""; 2];
    while let Some(token) = tokens.next() {
        let [earlier, last] = before;
        before = [last, token.word];
        // Outside of any bracket that is no block.
        let within = open.last().copied().unwrap_or(Some(Block::File));
        let next = tokens.peek().copied().unwrap_or(Token {
            word: "",
            at: text.len(),
        });
        if let (Some(within), true) = (within, starts && (token.word == "." || is_word(token.word)))
        {
            if edition >= Some(EDITION_2024)
                && matches!(within, Block::File | Block::Message)
                && matches!(token.word, "export" | "local")
                && matches!(next.word, "message" | "enum")
            {
                writer.replace(token, "");
                let which = if token.word == "local" { LOCAL } else { EXPORT };
                visibility.push((writer.place(next.at), which));
                continue;
            }
            starts = false;
            names = token.word == "reserved";
            ranges = token.word == "extensions";
            opens = opened(within, token.word);
            if within == Block::File && token.word == "import" {
                if edition >= Some(EDITION_2024) {
                    match next.word {
                        "option" => {
                            option_imports.push(imports);
                            writer.replace(tokens.next().expect("peeked"), "");
                        }
                        "weak" => return refuse(next.at, "edition 2024 has no weak imports"),
                        _ if !option_imports.is_empty() => {
                            return refuse(token.at, "option imports come after all others");
                        }
                        _ => {}
                    }
                }
                imports += 1;
            }
            if opens.is_none() && is_field(within, token.word) {
                if edition.is_some() {
                    check_field(token, next)?;
                    let labeled = matches!((token.word, next.word), ("repeated", _) | ("map", "<"));
                    if within != Block::Oneof && !labeled {
                        writer.insert(token.at, "optional ");
                    }
                } else {
                    // Of a group.
                    opens = Some(Block::Message);
                }
            }
            continue;
        }
        match token.word {
            ";" if starts && matches!(within, Some(Block::Extend | Block::Oneof)) => {
                return refuse(token.at, "expected a field");
            }
            ";" if within.is_some() => starts = true,
            "{" if opens == Some(Block::Extend) && next.word == "}" => {
                return refuse(next.at, "expected a field");
            }
            "{" if within.is_some() && opens.is_some() => {
                open.push(opens.take());
                starts = true;
            }
            "{" | "[" | "(" | "<" => open.push(None),
            "}" | "]" | ")" | ">" => starts |= open.pop().flatten().is_some(),
            word if names && within.is_some() && word.starts_with(['"', '\'']) => {
                if edition.is_some() {
                    return refuse(token.at, "Editions reserve names without quotes");
                }
                let name = word.trim_matches(['"', '\'']);
                if !is_plain(name)
                    && !name.contains('\\')
                    && matches!(last, "reserved" | ",")
                    && matches!(next.word, "," | ";")
                {
                    reserved.push((writer.place(token.at), name));
                    writer.replace(token, STAND_IN);
                }
            }
            // Two strings in a row would be one, so a name is quoted only where one can end.
            word if names
                && edition.is_some()
                && within.is_some()
                && is_word(word)
                && !matches!(word, "to" | "max")
                && matches!(next.word, "," | ";") =>
            {
                if word.starts_with('_') {
                    reserved.push((writer.place(token.at), word));
                    writer.replace(token, STAND_IN);
                } else {
                    writer.replace(token, &format!("\"{word}\""));
                }
            }
            // The parser takes no `-inf` and no `-nan`, whose sign says nothing.
            "inf" if last == "-" && earlier == "=" => writer.replace(token, "1e999"),
            "-" if last == "=" && next.word == "nan" => writer.replace(token, ""),
            // The parser takes no integer that only a floating-point number can hold.
            word if word.len() >= 20
                && word.chars().all(|c| c.is_ascii_digit())
                && next.word != "."
                && last != "."
                && word.parse::<u64>().is_err() =>
            {
                writer.insert(token.at + word.len(), ".0");
            }
            word if ranges
                && within.is_some()
                && next.word == "["
                && last != "to"
                && word.starts_with(|c: char| c.is_ascii_digit()) =>
            {
                writer.insert(token.at + word.len(), &format!(" to {word}"));
            }
            _ => {}
        }
    }
    writer.copy_to(text.len());
    Ok(Rewritten {
        text: writer.out.into(),
        author: text,
        edition,
        option_imports,
        visibility,
        reserved,
        changes: writer.changes,
    })
}

/// The rest of the `edition` statement, whose value may be several strings in a row.
fn read_edition(
    tokens: &mut Peekable<Tokens<'_>>,
    writer: &mut Writer<'_>,
) -> Result<i32, Refusal> {
    let end = writer.text.len();
    let place = |token: Option<&Token<'_>>| token.map_or(end, |token| token.at);
    if tokens.next_if(|token| token.word == "=").is_none() {
        return refuse(place(tokens.peek()), "expected \"=\" after edition");
    }
    let at = place(tokens.peek());
    let mut named = String::new();
    let mut written = "\"proto2\"";
    while let Some(part) = tokens.next_if(|token| token.word.starts_with(['"', '\''])) {
        named.push_str(part.word.trim_matches(['"', '\'']));
        writer.replace(part, std::mem::take(&mut written));
    }
    if !written.is_empty() {
        return refuse(at, "expected an edition such as \"2023\"");
    }
    match named.as_str() {
        "2023" => Ok(EDITION_2023),
        "2024" => Ok(EDITION_2024),
        _ if is_later(&named) => refuse_as(
            Class::Excluded,
            at,
            format!("edition {named:?} is later than this adapter covers"),
        ),
        _ => refuse(at, format!("there is no edition {named:?}")),
    }
}

/// Whether `descriptor.proto` names a later edition so (GRPC-P-61).
fn is_later(named: &str) -> bool {
    let editions = BUNDLED_POOL.get_enum_by_name("google.protobuf.Edition");
    (editions.expect("descriptor.proto declares it"))
        .get_value_by_name(&format!("EDITION_{named}"))
        .is_some_and(|edition| edition.number() > EDITION_2024)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    File,
    /// Its fields have labels, as those of an `extend` do.
    Message,
    Extend,
    Oneof,
    Enum,
    /// A service or an RPC.
    Service,
}

/// The block that a statement starting with `word` opens.
fn opened(within: Block, word: &str) -> Option<Block> {
    match (within, word) {
        (Block::File | Block::Message, "message") => Some(Block::Message),
        (Block::File | Block::Message, "extend") => Some(Block::Extend),
        (Block::File | Block::Message, "enum") => Some(Block::Enum),
        (Block::Message, "oneof") => Some(Block::Oneof),
        (Block::File, "service") | (Block::Service, "rpc") => Some(Block::Service),
        _ => None,
    }
}

fn is_field(within: Block, word: &str) -> bool {
    matches!(within, Block::Message | Block::Extend | Block::Oneof)
        && !matches!(word, "option" | "reserved" | "extensions")
        && (word == "." || is_word(word))
}

fn check_field(first: Token<'_>, next: Token<'_>) -> Result<(), Refusal> {
    match first.word {
        "optional" | "required" => refuse(
            first.at,
            format!(
                "Editions have the feature field_presence in place of the label {:?}",
                first.word
            ),
        ),
        "group" => refuse(first.at, NO_GROUPS),
        "repeated" if next.word == "group" => refuse(next.at, NO_GROUPS),
        _ => Ok(()),
    }
}

const NO_GROUPS: &str = "Editions have the feature message_encoding in place of groups";

/// What holds for a text of any syntax: brackets that match, within [`MAX_DEPTH`], and none
/// of the options that a descriptor has and a text may not state.
fn check_tokens(text: &str) -> Result<(), Refusal> {
    let mut open: Vec<&str> = Vec::new();
    let mut before = "";
    for Token { word, at } in Tokens::new(text) {
        match word {
            "{" | "[" | "(" | "<" if open.len() == MAX_DEPTH => {
                return refuse_as(
                    Class::NotSupported,
                    at,
                    format!("brackets are nested more than {MAX_DEPTH} deep"),
                );
            }
            "{" | "[" | "(" | "<" => open.push(word),
            "}" | "]" | ")" | ">"
                if !matches!(
                    (open.pop(), word),
                    (Some("{"), "}") | (Some("["), "]") | (Some("("), ")") | (Some("<"), ">")
                ) =>
            {
                return refuse(at, format!("this {word:?} closes nothing"));
            }
            "uninterpreted_option"
                if before == "option"
                    || matches!(before, "[" | ",") && open.last() == Some(&"[") =>
            {
                return refuse(at, "uninterpreted_option is no option to state");
            }
            "map_entry" if before == "option" => {
                return refuse(at, "map_entry is stated, where a map field declares one");
            }
            _ => {}
        }
        before = word;
    }
    Ok(())
}

/// The text with changes, made from front to back.
struct Writer<'a> {
    text: &'a str,
    /// How much of `text` is in `out`.
    written: usize,
    out: String,
    changes: Vec<Change>,
}

impl Writer<'_> {
    fn copy_to(&mut self, at: usize) {
        self.out.push_str(&self.text[self.written..at]);
        self.written = at;
    }

    fn insert(&mut self, at: usize, word: &str) {
        self.change(at, 0, word);
    }

    fn replace(&mut self, token: Token<'_>, word: &str) {
        self.change(token.at, token.word.len(), word);
    }

    fn change(&mut self, source: usize, replaced: usize, word: &str) {
        self.copy_to(source);
        self.changes.push(Change {
            at: self.out.len(),
            length: word.len(),
            source,
            replaced,
        });
        self.out.push_str(word);
        self.written += replaced;
    }

    /// Where the byte `source`, not yet written, will stand if nothing before it changes.
    fn place(&self, source: usize) -> usize {
        self.out.len() + (source - self.written)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Token<'a> {
    pub word: &'a str,
    pub at: usize,
}

fn is_word(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
}

/// Whether the parser reserves `name`.
fn is_plain(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Words, numbers, strings and single other characters, without space and comments. What is no
/// token passes as single characters.
#[derive(Clone)]
pub(crate) struct Tokens<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Tokens<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { text, at: 0 }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let rest = &self.text[self.at..];
            let first = rest.chars().next()?;
            let in_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
            let in_space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}');
            let end_of = |found: Option<usize>| found.unwrap_or(rest.len());
            let (length, skipped) = if in_space(first) {
                (end_of(rest.find(|c| !in_space(c))), true)
            } else if rest.starts_with("//") {
                (end_of(rest.find('\n')), true)
            } else if let Some(comment) = rest.strip_prefix("/*") {
                let end = comment.find("*/").map(|end| end + 4);
                (end_of(end), true)
            } else if in_word(first) {
                (end_of(rest.find(|c| !in_word(c))), false)
            } else if matches!(first, '"' | '\'') {
                (string_length(rest, first), false)
            } else {
                (first.len_utf8(), false)
            };
            let at = self.at;
            self.at += length;
            if !skipped {
                let word = &rest[..length];
                return Some(Token { word, at });
            }
        }
    }
}

/// To the closing quote, or to the end of the line if there is none, which no parser takes.
fn string_length(rest: &str, quote: char) -> usize {
    let mut escaped = false;
    for (at, c) in rest.char_indices().skip(1) {
        match c {
            '\n' => return at,
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            _ if c == quote => return at + 1,
            _ => {}
        }
    }
    rest.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTHORED: &str = r#"// About the file.
edition = "20" '24'; // 2024
package a.b;
import public "google/protobuf/any.proto";
import option "google/protobuf/cpp_features.proto";
option features.field_presence = IMPLICIT;
/* optional */ export message M {
  option (o) = { a { b: ";" } c: [1, 2] };
  // A field.
  string message_of = 1 [default = "}", (x) = { y { } }];
  repeated .a.b.M m = 2;
  map<string, M> by = 3;
  map.Type odd = 4;
  oneof pick { int32 a = 5; M b = 6; }
  extensions 10 to 20 [declaration = { number: 10 }];
  reserved 7, 21 to max;
  reserved old, older;
  local enum E { option allow_alias = true; reserved OLD; reserved -1; A = 0; }
  message N { M m = 1; };
  extend M { int32 more = 10; }
}
service S {
  option deprecated = true;
  rpc U(M) returns (stream M) { option idempotency_level = IDEMPOTENT; }
  rpc V(M) returns (M);
}
"#;

    #[test]
    fn an_editions_text_parses_as_proto2() {
        let proto2 = r#"// About the file.
syntax = "proto2" ; // 2024
package a.b;
import public "google/protobuf/any.proto";
import  "google/protobuf/cpp_features.proto";
option features.field_presence = IMPLICIT;
/* optional */  message M {
  option (o) = { a { b: ";" } c: [1, 2] };
  // A field.
  optional string message_of = 1 [default = "}", (x) = { y { } }];
  repeated .a.b.M m = 2;
  map<string, M> by = 3;
  optional map.Type odd = 4;
  oneof pick { int32 a = 5; M b = 6; }
  extensions 10 to 20 [declaration = { number: 10 }];
  reserved 7, 21 to max;
  reserved "old", "older";
   enum E { option allow_alias = true; reserved "OLD"; reserved -1; A = 0; }
  message N { optional M m = 1; };
  extend M { optional int32 more = 10; }
}
service S {
  option deprecated = true;
  rpc U(M) returns (stream M) { option idempotency_level = IDEMPOTENT; }
  rpc V(M) returns (M);
}
"#;
        let rewritten = rewrite(AUTHORED).expect("an Editions text");
        assert_eq!(rewritten.text, proto2);
        assert_eq!(rewritten.edition, Some(EDITION_2024));
        assert_eq!(rewritten.option_imports, [1]);
        let marked: Vec<_> = (rewritten.visibility.iter())
            .map(|&(at, which)| (&proto2[at..at + 6], which))
            .collect();
        assert_eq!(marked, [("messag", EXPORT), ("enum E", LOCAL)]);
    }

    /// Every word the author wrote and the rewriting kept is found where the author wrote it.
    #[test]
    fn a_place_leads_back_to_the_authors_text() {
        let rewritten = rewrite(AUTHORED).expect("an Editions text");
        let kept = [
            "package",
            "M m = 2",
            "string message_of",
            "older",
            "odd",
            "more",
            "A = 0",
            "rpc V",
        ];
        for word in kept {
            let at = rewritten.text.find(word).expect(word);
            assert_eq!(Some(rewritten.source(at)), AUTHORED.find(word), "{word}");
        }
        let added = rewritten.text.find("optional string").expect("added");
        assert_eq!(Some(rewritten.source(added)), AUTHORED.find("string"));
        assert_eq!(rewritten.source(rewritten.text.len()), AUTHORED.len());
    }

    #[test]
    fn other_texts_are_not_touched() {
        for text in [
            "",
            "syntax = \"proto3\"; message M { optional string s = 1; reserved \"a\"; }",
            "message edition { required group G = 1 { } }",
        ] {
            let rewritten = rewrite(text).expect(text);
            assert_eq!(rewritten.text, text);
            assert_eq!(rewritten.edition, None);
        }
    }

    /// Each with the word that is refused.
    #[test]
    fn what_editions_took_away_is_refused_in_its_place() {
        for (body, word) in [
            ("message M { optional string s = 1; }", "optional"),
            ("message M { required string s = 1; }", "required"),
            ("message M { repeated group G = 1 { } }", "group"),
            ("message M { group G = 1 { } }", "group"),
            ("message M { oneof o { group G = 1 { } } }", "group"),
            ("message M { reserved \"a\"; }", "\"a\""),
            ("message M { reserved b, \"a\"; }", "\"a\""),
            ("enum E { reserved 'a'; A = 0; }", "'a'"),
            ("message M { ) }", ")"),
            ("}", "}"),
            ("option uninterpreted_option = { };", "uninterpreted"),
            (
                "message M { int32 a = 1 [uninterpreted_option = { }]; }",
                "uninterpreted",
            ),
            ("message M { option map_entry = true; }", "map_entry"),
        ] {
            let text = format!("edition = \"2023\"; {body}");
            let refusal = rewrite(&text).expect_err(&text);
            assert_eq!(Some(refusal.at), text.find(word), "{text}");
        }
        for (text, at) in [
            ("edition = \"2022\";", 10),
            ("edition = 2023;", 10),
            ("edition \"2023\";", 8),
            ("edition =", 9),
            ("edition = \"2024\"; import weak \"a.proto\";", 25),
            ("edition = \"2024\"; import option \"a\"; import \"b\";", 37),
        ] {
            assert_eq!(rewrite(text).expect_err(text).at, at, "{text}");
        }
    }

    /// The parser joins strings that follow one another, so these stay for it to refuse.
    #[test]
    fn reserved_names_without_a_comma_stay_wrong() {
        let text = "edition = \"2023\"; message M { reserved foo bar; }";
        let rewritten = rewrite(text).expect("for the parser to refuse");
        assert!(rewritten.text.contains("reserved foo \"bar\";"));
    }

    /// Of 2023 they stay, so that the parser refuses them.
    #[test]
    fn the_words_of_2024_mean_nothing_in_2023() {
        let text = "edition = \"2023\"; import option \"a\"; export message M { }";
        let rewritten = rewrite(text).expect("for the parser to refuse");
        assert!(rewritten.text.contains("import option") && rewritten.text.contains("export"));
    }

    #[test]
    fn brackets_are_bounded_in_every_text() {
        for head in ["", "syntax = \"proto3\";", "edition = \"2023\";"] {
            for open in ["{ a ", "< a ", "[ "] {
                let nested = |depth: usize| format!("{head} option (o) = {}", open.repeat(depth));
                rewrite(&nested(MAX_DEPTH)).expect("for the parser to refuse");
                assert!(rewrite(&nested(MAX_DEPTH + 1)).is_err(), "{head} {open}");
            }
        }
        // Not in a comment or a string.
        let text = format!("// {0}\n/* {0} */ option a = \"{0}\";", "{".repeat(200));
        rewrite(&text).expect("nothing is nested");
    }
}
