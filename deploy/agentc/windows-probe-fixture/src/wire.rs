//! The little JSON and shell text the coordinator rows speak, without a
//! dependency: a launch's coordinator calls and their answers, a reviewer's
//! candidate call and its reply, and the shell words of the command the
//! candidate is asked to run.
//!
//! The host writes compact JSON objects, one per line. Only the top level
//! of an object is read here ([`top_level`]); a nested value is kept as its
//! raw text and read again when it matters.

/// The answer the host gave one coordinator call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// `{"ok":true,"data":…}`, with the data's raw text.
    Data(String),
    /// `{"ok":false,"error":"<code>",…}`, with the code.
    Refused(String),
    /// Anything else.
    Malformed,
}

/// `line` as an [`Answer`]: an `ok` answer without a `data` key, or a
/// refusal without a string `error`, is [`Answer::Malformed`].
pub fn answer(line: &str) -> Answer {
    let (data, error) = (top_level(line, "data"), top_level(line, "error"));
    match (top_level(line, "ok"), data, error.and_then(string_value)) {
        (Some("true"), Some(data), _) => Answer::Data(data.to_owned()),
        (Some("false"), _, Some(code)) => Answer::Refused(code),
        _ => Answer::Malformed,
    }
}

/// `text` as a JSON string literal.
pub fn json_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if c.is_control() => quoted.push_str(&format!("\\u{:04x}", c as u32)),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// The raw text of the value of `key` at the top level of the JSON object
/// `text`, or `None` when it has no such key or is not an object.
pub fn top_level<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let bytes = text.as_bytes();
    let mut at = skip_space(bytes, 0);
    (bytes.get(at) == Some(&b'{')).then_some(())?;
    at = skip_space(bytes, at + 1);
    while bytes.get(at) == Some(&b'"') {
        let key_end = skip_string(bytes, at)?;
        let colon = skip_space(bytes, key_end);
        (bytes.get(colon) == Some(&b':')).then_some(())?;
        let start = skip_space(bytes, colon + 1);
        let end = skip_value(bytes, start)?;
        if &text[at + 1..key_end - 1] == key {
            return Some(&text[start..end]);
        }
        at = skip_space(bytes, end);
        (bytes.get(at) == Some(&b',')).then_some(())?;
        at = skip_space(bytes, at + 1);
    }
    None
}

/// The first index at or after `at` that is not JSON white space.
fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(|b| b" \t\r\n".contains(b)) {
        at += 1;
    }
    at
}

/// The index just after the string that opens at `at`.
fn skip_string(bytes: &[u8], at: usize) -> Option<usize> {
    let mut index = at + 1;
    loop {
        match bytes.get(index)? {
            b'\\' => index += 2,
            b'"' => return Some(index + 1),
            _ => index += 1,
        }
    }
}

/// The index just after the value that starts at `at`: a string, an
/// object or array (strings inside skipped whole), or a bare word. An
/// empty bare word, as in `"key":}`, is no value and is `None`.
fn skip_value(bytes: &[u8], at: usize) -> Option<usize> {
    match bytes.get(at)? {
        b'"' => skip_string(bytes, at),
        b'{' | b'[' => skip_nested(bytes, at),
        _ => {
            let length = bytes[at..].iter().position(|b| b",}] \t\r\n".contains(b));
            let length = length.unwrap_or(bytes.len() - at);
            (length > 0).then_some(at + length)
        }
    }
}

/// The index just after the object or array that opens at `at`.
fn skip_nested(bytes: &[u8], at: usize) -> Option<usize> {
    let (mut depth, mut index) = (0_usize, at);
    loop {
        match bytes.get(index)? {
            b'"' => index = skip_string(bytes, index)?,
            b'{' | b'[' => (depth, index) = (depth + 1, index + 1),
            b'}' | b']' if depth == 1 => return Some(index + 1),
            b'}' | b']' => (depth, index) = (depth - 1, index + 1),
            _ => index += 1,
        }
    }
}

/// The text of the JSON string literal `raw`; `None` for anything else.
pub fn string_value(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut text = String::new();
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            text.push(character);
            continue;
        }
        text.push(match characters.next()? {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => unicode(&mut characters)?,
            other => other,
        });
    }
    Some(text)
}

/// The character of a `\uXXXX` escape whose four digits come next; one
/// half of a surrogate pair reads as the replacement character. Anything
/// but exactly four hexadecimal digits is `None`, as JSON requires.
fn unicode(characters: &mut std::str::Chars<'_>) -> Option<char> {
    let digits: String = characters.by_ref().take(4).collect();
    let hex = digits.len() == 4 && digits.chars().all(|c| c.is_ascii_hexdigit());
    hex.then_some(())?;
    let code = u32::from_str_radix(&digits, 16).ok()?;
    Some(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER))
}

/// The bytes of hexadecimal text, or `None` for anything else, including
/// a sign, which `from_str_radix` would accept.
pub fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    let digits = text.as_bytes();
    digits.len().is_multiple_of(2).then_some(())?;
    digits.iter().all(u8::is_ascii_hexdigit).then_some(())?;
    let pair = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok();
    digits.chunks(2).map(pair).collect()
}

/// What the candidate pipe's reply says a command printed, when it ran
/// with status 0; otherwise why not.
pub fn candidate_output(line: &str) -> Result<String, String> {
    let Some(ran) = top_level(line, "ran") else {
        let failed = top_level(line, "failed").and_then(string_value);
        return Err(failed.unwrap_or_else(|| "the reply is malformed".to_owned()));
    };
    let status = top_level(ran, "status").unwrap_or("none");
    if status != "0" {
        return Err(format!("the command ended with status {status}"));
    }
    let output = top_level(ran, "output").and_then(string_value);
    let bytes = output.as_deref().and_then(hex_bytes);
    let bytes = bytes.ok_or_else(|| "the output is not hexadecimal".to_owned())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `text` as one single-quoted POSIX shell word, for a candidate command
/// the candidate's shell evaluates.
pub fn single_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_data_a_refusal_with_its_code_or_malformed() {
        let data = r#"{"data":{"launch":"l1","ok":false},"ok":true}"#;
        assert_eq!(
            answer(data),
            Answer::Data(r#"{"launch":"l1","ok":false}"#.into())
        );
        let refused =
            r#"{"error":"read_only","message":"a reviewer launch may only read","ok":false}"#;
        assert_eq!(answer(refused), Answer::Refused("read_only".into()));
        assert_eq!(answer(r#"{"ok":"yes"}"#), Answer::Malformed);
        assert_eq!(answer("not json"), Answer::Malformed);
    }

    #[test]
    fn an_ok_answer_without_data_is_malformed() {
        assert_eq!(answer(r#"{"ok":true}"#), Answer::Malformed);
        assert_eq!(
            answer(r#"{"ok":true,"data":null}"#),
            Answer::Data("null".into())
        );
    }

    #[test]
    fn an_ok_answer_with_nothing_after_data_is_malformed() {
        assert_eq!(answer(r#"{"ok":true,"data":}"#), Answer::Malformed);
        assert_eq!(answer(r#"{"ok":true,"data": }"#), Answer::Malformed);
        assert_eq!(answer(r#"{"data":,"ok":true}"#), Answer::Malformed);
        assert_eq!(answer(r#"{"ok":true,"data":0}"#), Answer::Data("0".into()));
    }

    #[test]
    fn hexadecimal_text_is_ascii_hexadecimal_digits_only() {
        assert_eq!(hex_bytes("+f"), None);
        assert_eq!(hex_bytes("-f"), None);
        assert_eq!(hex_bytes("0aFf"), Some(vec![10, 255]));
        assert_eq!(hex_bytes(""), Some(vec![]));
    }

    #[test]
    fn a_unicode_escape_needs_exactly_four_hexadecimal_digits() {
        assert_eq!(string_value(r#""\u+041""#), None);
        assert_eq!(string_value(r#""\u041""#), None);
        assert_eq!(string_value(r#""A""#), Some("A".into()));
    }

    #[test]
    fn only_the_top_level_is_read_and_nested_strings_are_skipped_whole() {
        let text = r#" { "a" : [1, {"b": "}],\"x"}], "b" : "two\"", "c": 3 } "#;
        assert_eq!(top_level(text, "b"), Some(r#""two\"""#));
        assert_eq!(top_level(text, "c"), Some("3"));
        assert_eq!(top_level(text, "x"), None);
        assert_eq!(string_value(r#""two\"\\\u0041""#), Some("two\"\\A".into()));
    }

    #[test]
    fn a_json_string_escapes_quotes_backslashes_and_control_characters() {
        let quoted = json_string("a\"b\\c\nd");
        assert_eq!(quoted, r#""a\"b\\c\u000ad""#);
        assert_eq!(string_value(&quoted), Some("a\"b\\c\nd".into()));
    }

    #[test]
    fn a_candidate_reply_gives_the_output_of_a_command_that_ran_with_status_0() {
        let ran =
            r#"{"ran":{"note":null,"output":"6572726f723a350a","status":0,"truncated":false}}"#;
        assert_eq!(candidate_output(ran), Ok("error:5\n".into()));
        let status = r#"{"ran":{"note":null,"output":"","status":126,"truncated":false}}"#;
        assert!(candidate_output(status).unwrap_err().contains("126"));
        let failed = r#"{"failed":"the launch is ending"}"#;
        assert_eq!(candidate_output(failed), Err("the launch is ending".into()));
    }

    #[test]
    fn a_shell_word_keeps_backslashes_and_closes_around_each_quote() {
        let pipe = single_quoted(r"\\.\pipe\agentc-coordinator-1");
        assert_eq!(pipe, r"'\\.\pipe\agentc-coordinator-1'");
        assert_eq!(single_quoted("it's"), r"'it'\''s'");
        assert_eq!(hex_bytes("0a4"), None);
    }

    /// Every `.rs` file below `directory`, recursively.
    fn sources(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
        let entries = std::fs::read_dir(directory)
            .unwrap()
            .map(|e| e.unwrap().path());
        let (directories, files): (Vec<_>, Vec<_>) = entries.partition(|path| path.is_dir());
        let nested = directories.iter().flat_map(|d| sources(d));
        let own = files
            .into_iter()
            .filter(|f| f.extension().is_some_and(|e| e == "rs"));
        own.chain(nested).collect()
    }

    /// Every name in `text` that starts with `prefix` and goes on in
    /// capitals, digits and `_`.
    fn names_after(text: &str, prefix: &str) -> Vec<String> {
        let rest = text.split(prefix).skip(1);
        let name = |rest: &str| {
            let end =
                rest.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'));
            format!("{prefix}{}", &rest[..end.unwrap_or(rest.len())])
        };
        rest.map(name).collect()
    }

    #[test]
    fn the_only_coordinator_variable_any_source_names_is_the_publication_socket() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let files = sources(&root);
        assert!(files.len() > 10, "{files:?}");
        let prefix = ["AGENT", "_COORDINATOR_"].concat();
        let socket = format!("{prefix}CANDIDATE_PUSH_SOCKET");
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            for name in names_after(&text, &prefix) {
                assert_eq!(name, socket, "{} names {name}", file.display());
            }
        }
    }
}
