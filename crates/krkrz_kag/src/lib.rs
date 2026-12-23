//! KAG scenario tokenization. Native execution uses `krkrz_kag::native`.
use anyhow::{Context, Result, ensure};
use krkrz_core::SourceLocation;
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::BTreeMap};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Tag {
    pub name: String,
    /// Attribute order is significant in KAGParserEx.
    pub attributes: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Kind {
    Text(String),
    Tag(Tag),
    Label {
        name: String,
        caption: Option<String>,
    },
    Newline,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Token {
    pub location: SourceLocation,
    pub kind: Kind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scenario {
    pub storage: String,
    pub tokens: Vec<Token>,
    pub labels: BTreeMap<String, usize>,
}

fn tag(input: &str) -> Result<Tag> {
    let mut rest = input.trim_start();
    let name_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
    ensure!(name_len > 0, "empty KAG tag");
    let mut name = rest[..name_len].to_owned();
    name.make_ascii_lowercase();
    rest = rest[name_len..].trim_start();
    let mut attributes = Vec::new();
    while !rest.is_empty() {
        let key_len = rest
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(rest.len());
        ensure!(key_len > 0, "missing attribute name");
        let mut key = rest[..key_len].to_owned();
        key.make_ascii_lowercase();
        rest = rest[key_len..].trim_start();
        let value = if let Some(after_eq) = rest.strip_prefix('=') {
            rest = after_eq.trim_start();
            ensure!(!rest.is_empty(), "missing value for KAG attribute {key}");
            let (quote, after_q) = if let Some(r) = rest.strip_prefix('\'') {
                (Some('\''), r)
            } else if let Some(r) = rest.strip_prefix('"') {
                (Some('"'), r)
            } else {
                (None, rest)
            };
            rest = after_q;
            let mut value = String::new();
            let mut closed = quote.is_none();
            let mut done = false;
            while !done {
                if let Some(c) = rest.chars().next() {
                    if Some(c) == quote {
                        closed = true;
                        rest = &rest[c.len_utf8()..];
                        done = true;
                    } else if quote.is_none() && c.is_whitespace() {
                        done = true;
                    } else if c == '`' {
                        rest = &rest[1..];
                        let escaped = rest.chars().next().context("truncated KAG escape")?;
                        value.push(escaped);
                        rest = &rest[escaped.len_utf8()..];
                    } else {
                        value.push(c);
                        rest = &rest[c.len_utf8()..];
                    }
                } else {
                    done = true;
                }
            }
            ensure!(closed, "unterminated KAG attribute quote");
            ensure!(
                rest.chars().next().is_none_or(char::is_whitespace),
                "missing whitespace after KAG attribute"
            );
            value
        } else {
            "true".into()
        };
        attributes.push((key, value));
        rest = rest.trim_start();
    }
    Ok(Tag { name, attributes })
}

impl Scenario {
    pub fn parse(storage: &str, source: &str) -> Result<Self> {
        let lines: Vec<&str> = source.lines().collect();
        let mut tokens = Vec::new();
        let mut labels = BTreeMap::new();
        let mut line = 0;
        while line < lines.len() {
            let original = line;
            let mut text = Cow::Borrowed(lines[line].trim_end_matches('\r'));
            line += 1;
            let at = SourceLocation {
                storage: storage.into(),
                line: original + 1,
                column: 1,
            };
            if text.starts_with(';') || text.is_empty() {
                // Skip comment or empty line.
            } else if let Some(label) = text.strip_prefix('*') {
                let (name, caption) = label
                    .split_once('|')
                    .map_or((label, None), |(n, c)| (n, Some(c.to_owned())));
                ensure!(
                    !name.is_empty() && labels.insert(name.into(), tokens.len()).is_none(),
                    "duplicate or empty KAG label: {name}"
                );
                tokens.push(Token {
                    location: at,
                    kind: Kind::Label {
                        name: name.into(),
                        caption,
                    },
                });
            } else {
                let mut multiline = false;
                while text.ends_with(" \\") {
                    multiline = true;
                    let owned = text.to_mut();
                    owned.truncate(owned.len() - 1);
                    let continuation = lines
                        .get(line)
                        .context("missing multiline KAG continuation")?
                        .strip_prefix(';')
                        .context("KAG continuation must start with ';'")?;
                    owned.push_str(continuation);
                    line += 1;
                }
                if let Some(command) = text.strip_prefix('@') {
                    tokens.push(Token {
                        location: at.clone(),
                        kind: Kind::Tag(
                            tag(command).with_context(|| format!("{storage}:{}", at.line))?,
                        ),
                    });
                } else {
                    let s = text.as_ref();
                    let mut i = 0;
                    let mut literal = String::new();
                    let mut column = 1;
                    let mut stop = false;
                    while i < s.len() && !stop {
                        if s.as_bytes()[i] == b'[' && s.as_bytes().get(i + 1) == Some(&b'[') {
                            literal.push('[');
                            i += 2;
                            column += 2;
                        } else if s.as_bytes()[i] != b'[' {
                            let c = s[i..].chars().next().unwrap();
                            literal.push(c);
                            i += c.len_utf8();
                            column += c.len_utf16();
                        } else {
                            if !literal.is_empty() {
                                tokens.push(Token {
                                    location: at.clone(),
                                    kind: Kind::Text(std::mem::take(&mut literal)),
                                });
                            }
                            let start = i + 1;
                            let tag_column = column;
                            i += 1;
                            column += 1;
                            let mut quote = None;
                            let mut closed = false;
                            while i < s.len() && !closed {
                                let c = s[i..].chars().next().unwrap();
                                if c == '`' {
                                    i += 1;
                                    let esc = s[i..]
                                        .chars()
                                        .next()
                                        .context("truncated KAG tag escape")?;
                                    i += esc.len_utf8();
                                    column += 1 + esc.len_utf16();
                                } else if quote == Some(c) {
                                    quote = None;
                                    i += c.len_utf8();
                                    column += c.len_utf16();
                                } else if quote.is_none() && matches!(c, '\'' | '"') {
                                    quote = Some(c);
                                    i += c.len_utf8();
                                    column += c.len_utf16();
                                } else if quote.is_none() && c == ']' {
                                    closed = true;
                                } else {
                                    i += c.len_utf8();
                                    column += c.len_utf16();
                                }
                            }
                            ensure!(
                                closed,
                                "{storage}:{}:{tag_column}: unterminated KAG tag",
                                at.line
                            );
                            tokens.push(Token {
                                location: SourceLocation {
                                    column: tag_column,
                                    ..at.clone()
                                },
                                kind: Kind::Tag(tag(&s[start..i])?),
                            });
                            i += 1;
                            column += 1;
                            if multiline {
                                stop = true;
                            }
                        }
                    }
                    if !literal.is_empty() {
                        tokens.push(Token {
                            location: at.clone(),
                            kind: Kind::Text(literal),
                        });
                    }
                    if !multiline {
                        tokens.push(Token {
                            location: at,
                            kind: Kind::Newline,
                        });
                    }
                    ensure!(tokens.len() <= 1_000_000, "KAG token limit exceeded");
                }
            }
        }
        Ok(Self {
            storage: storage.into(),
            tokens,
            labels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quoted_brackets_order_and_multiline() {
        let s = Scenario::parse(
            "test.ks",
            ";comment\n*start|Title\n[[hello[tag a=\"x] y\" b=2]\n@line a=1 \\\n; b=2",
        )
        .unwrap();
        assert_eq!(s.labels["start"], 0);
        assert_eq!(s.tokens[1].kind, Kind::Text("[hello".into()));
        let Kind::Tag(t) = &s.tokens[2].kind else {
            panic!()
        };
        assert_eq!(
            t.attributes,
            [("a".into(), "x] y".into()), ("b".into(), "2".into())]
        );
        assert!(matches!(&s.tokens[4].kind, Kind::Tag(t) if t.attributes.len() == 2));
    }
}

pub mod native;
