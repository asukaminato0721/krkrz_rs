use crate::{Preprocessor, Value, vm::LineCol};
use anyhow::{Result, bail, ensure};
use std::collections::VecDeque;

// Upstream tjsLex.cpp defines TJS_iswspace / TJS_iswalpha / TJS_iswdigit without locale collation:
// code points >= 0x100 are identifier characters and never whitespace.
fn is_tjs_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic() || (c as u32) >= 0x100
}

fn is_ident_continue(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit() || c == '$'
}
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Name(String),
    Regex { pattern: String, flags: String },
    Literal(Value),
    Symbol(&'static str),
    Eof,
}
#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Kind,
    pub location: LineCol,
}
struct Lexer<'a> {
    source: &'a str,
    pos: usize,
    line: u32,
    column: u32,
    pending: VecDeque<Token>,
    interpolation_depth: usize,
    preprocessor: Option<&'a mut Preprocessor>,
    conditionals: Vec<bool>,
    reserved: bool,
    expect_operand: bool,
    last_was_control: bool,
    control_parentheses: Vec<bool>,
}
impl Lexer<'_> {
    fn escape(&mut self) -> Result<Vec<u16>> {
        let ch = self
            .bump()
            .ok_or_else(|| anyhow::anyhow!("truncated string escape"))?;
        if ch == 'x' || ch == 'X' {
            let (mut n, mut count) = (0, 0);
            while count < 4 {
                let Some(d) = self.peek().and_then(|c| c.to_digit(16)) else {
                    break;
                };
                self.bump();
                n = n * 16 + d;
                count += 1;
            }
            Ok(if n == 0 { vec![] } else { vec![n as u16] })
        } else if ch == '0' {
            let mut n = 0u16;
            while let Some(d) = self.peek().and_then(|c| c.to_digit(8)) {
                self.bump();
                n = n.wrapping_mul(8).wrapping_add(d as u16);
            }
            Ok(if n == 0 { vec![] } else { vec![n] })
        } else {
            let ch = match ch {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'v' => '\u{b}',
                'a' => '\u{7}',
                v => v,
            };
            Ok(ch.encode_utf16(&mut [0; 2]).to_vec())
        }
    }
    fn interpolation(&mut self) -> Result<Vec<Token>> {
        self.interpolation_depth += 1;
        ensure!(
            self.interpolation_depth <= 64,
            "TJS interpolation nesting exceeds limit"
        );
        let at = self.location();
        self.bump();
        while self.peek().is_some_and(is_tjs_space) {
            self.bump();
        }
        let quote = self.bump().unwrap();
        let symbol = |s: &'static str| Token {
            kind: Kind::Symbol(s),
            location: at,
        };
        let literal = |s: Vec<u16>| Token {
            kind: Kind::Literal(Value::from_utf16(s)),
            location: at,
        };
        let mut tokens = vec![symbol("("), literal(vec![])];
        let mut units = vec![];
        loop {
            let ch = self
                .bump()
                .ok_or_else(|| anyhow::anyhow!("unterminated interpolated string"))?;
            if ch == quote {
                break;
            }
            if ch == '\\' {
                units.extend(self.escape()?);
                continue;
            }
            let terminator = if ch == '&' {
                Some(";")
            } else if ch == '$' && self.peek() == Some('{') {
                self.bump();
                Some("}")
            } else {
                None
            };
            if let Some(terminator) = terminator {
                if !units.is_empty() {
                    tokens.push(symbol("+"));
                    tokens.push(literal(std::mem::take(&mut units)));
                }
                tokens.push(symbol("+"));
                tokens.push(Token {
                    kind: Kind::Name("string".into()),
                    location: at,
                });
                tokens.push(symbol("("));
                self.expect_operand = true;
                let mut nesting = 0usize;
                let mut closed = false;
                while !closed {
                    let token = self.next()?;
                    ensure!(
                        token.kind != Kind::Eof,
                        "unterminated interpolation expression"
                    );
                    if let Kind::Symbol(s) = token.kind {
                        if s == terminator && nesting == 0 {
                            closed = true;
                        } else {
                            if matches!(s, "(" | "[" | "%[" | "{") {
                                nesting += 1;
                            }
                            if matches!(s, ")" | "]" | "}") {
                                ensure!(nesting > 0, "unbalanced interpolation expression");
                                nesting -= 1;
                            }
                            tokens.push(token);
                        }
                    } else {
                        tokens.push(token);
                    }
                    ensure!(
                        tokens.len() < 1_000_000,
                        "interpolation token limit exceeded"
                    );
                }
                tokens.push(symbol(")"));
            } else {
                units.extend(ch.encode_utf16(&mut [0; 2]).iter().copied());
            }
        }
        if !units.is_empty() {
            tokens.push(symbol("+"));
            tokens.push(literal(units));
        }
        tokens.push(symbol(")"));
        self.interpolation_depth -= 1;
        Ok(tokens)
    }
    #[inline]
    fn location(&self) -> LineCol {
        LineCol {
            line: self.line,
            column: self.column,
        }
    }
    fn peek(&self) -> Option<char> {
        self.source[self.pos..].chars().next()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        if c == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += c.len_utf16() as u32;
        }
        Some(c)
    }
    fn skip_comment(&mut self, stop_at_cr: bool) -> Result<bool> {
        if self.source[self.pos..].starts_with("//") {
            while self
                .peek()
                .is_some_and(|c| c != '\n' && (!stop_at_cr || c != '\r'))
            {
                self.bump();
            }
            Ok(true)
        } else if self.source[self.pos..].starts_with("/*") {
            self.bump();
            self.bump();
            let mut depth = 1;
            while depth > 0 {
                if self.source[self.pos..].starts_with("/*") {
                    self.bump();
                    self.bump();
                    depth += 1;
                } else if self.source[self.pos..].starts_with("*/") {
                    self.bump();
                    self.bump();
                    depth -= 1;
                } else {
                    ensure!(self.bump().is_some(), "unterminated TJS comment");
                }
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn directive(&mut self) -> Result<bool> {
        if self.preprocessor.is_none() {
            return Ok(false);
        }
        let directive = ["@endif", "@set", "@if"]
            .into_iter()
            .find(|d| self.source[self.pos..].starts_with(d));
        let Some(directive) = directive else {
            return Ok(false);
        };
        for _ in directive.chars() {
            self.bump();
        }
        if directive == "@endif" {
            ensure!(self.conditionals.pop().is_some(), "unmatched @endif");
            return Ok(true);
        }
        while self.peek().is_some_and(is_tjs_space) {
            self.bump();
        }
        ensure!(self.bump() == Some('('), "expected '(' after {directive}");
        let start = self.pos;
        let mut nesting = 0;
        loop {
            match self.peek() {
                Some(')') if nesting == 0 => break,
                Some('(') => nesting += 1,
                Some(')') => nesting -= 1,
                None => bail!("unterminated {directive} expression"),
                _ => (),
            }
            ensure!(nesting <= 128, "preprocessor parentheses exceed limit");
            self.bump();
        }
        let end = self.pos;
        self.bump();
        let active = self.conditionals.last().copied().unwrap_or(true);
        let value = if active {
            self.preprocessor
                .as_mut()
                .unwrap()
                .evaluate(&self.source[start..end])?
        } else {
            0
        };
        if directive == "@if" {
            ensure!(
                self.conditionals.len() < 128,
                "preprocessor conditional nesting exceeds limit"
            );
            self.conditionals.push(active && value != 0);
        }
        Ok(true)
    }
    fn skip(&mut self) -> Result<()> {
        let mut scanning = true;
        while scanning {
            while self.peek().is_some_and(is_tjs_space) {
                self.bump();
            }
            if self.skip_comment(false)? || self.directive()? {
                // Keep skipping after comment or preprocessor directive.
            } else if self.conditionals.last() == Some(&false) {
                ensure!(self.bump().is_some(), "unterminated @if");
            } else {
                scanning = false;
            }
        }
        Ok(())
    }
    fn next(&mut self) -> Result<Token> {
        let token = self.next_inner()?;
        self.expect_operand = match &token.kind {
            Kind::Name(n) => matches!(
                n.as_str(),
                "return"
                    | "throw"
                    | "typeof"
                    | "delete"
                    | "invalidate"
                    | "isvalid"
                    | "instanceof"
                    | "incontextof"
                    | "new"
                    | "case"
                    | "else"
                    | "int"
                    | "real"
                    | "string"
            ),
            Kind::Literal(_) | Kind::Regex { .. } | Kind::Eof => false,
            Kind::Symbol("(") => {
                self.control_parentheses.push(self.last_was_control);
                true
            }
            Kind::Symbol(")") => self.control_parentheses.pop().unwrap_or(false),
            Kind::Symbol(s) => !matches!(*s, "]" | "++" | "--"),
        };
        self.last_was_control = matches!(
            &token.kind,
            Kind::Name(n) if matches!(n.as_str(), "if" | "while" | "for" | "with" | "switch" | "catch")
        );
        Ok(token)
    }
    fn next_inner(&mut self) -> Result<Token> {
        if let Some(token) = self.pending.pop_front() {
            return Ok(token);
        }
        self.skip()?;
        let location = self.location();
        let Some(c) = self.peek() else {
            ensure!(self.conditionals.is_empty(), "unterminated @if");
            return Ok(Token {
                kind: Kind::Eof,
                location,
            });
        };
        if c == '@'
            && self.source[self.pos + 1..]
                .trim_start_matches(is_tjs_space)
                .starts_with(['\'', '"'])
        {
            let tokens = self.interpolation()?;
            self.pending.extend(tokens);
            return self.next_inner();
        }
        let kind =
            if self.source[self.pos..].starts_with("<%") {
                self.bump();
                self.bump();
                let mut bytes = vec![];
                let mut pending = None;
                loop {
                    ensure!(self.peek().is_some(), "unterminated octet literal");
                    if self.source[self.pos..].starts_with("%>") {
                        self.bump();
                        self.bump();
                        if let Some(byte) = pending {
                            bytes.push(byte);
                        }
                        break;
                    }
                    if self.source[self.pos..].starts_with("//") {
                        while self.peek().is_some_and(|c| c != '\n' && c != '\r') {
                            self.bump();
                        }
                        continue;
                    }
                    if self.source[self.pos..].starts_with("/*") {
                        self.bump();
                        self.bump();
                        let mut depth = 1;
                        while depth > 0 {
                            if self.source[self.pos..].starts_with("/*") {
                                self.bump();
                                self.bump();
                                depth += 1;
                            } else if self.source[self.pos..].starts_with("*/") {
                                self.bump();
                                self.bump();
                                depth -= 1;
                            } else {
                                ensure!(self.bump().is_some(), "unterminated octet comment");
                            }
                        }
                        continue;
                    }
                    let ch = self.bump().unwrap();
                    if let Some(digit) = ch.to_digit(16) {
                        if let Some(high) = pending.take() {
                            bytes.push((high << 4) | digit as u8);
                        } else {
                            pending = Some(digit as u8);
                        }
                    } else if ch == ','
                        && let Some(byte) = pending.take()
                    {
                        bytes.push(byte);
                    }
                    ensure!(bytes.len() <= 64 << 20, "octet literal exceeds size limit");
                }
                ensure!(bytes.len() <= 64 << 20, "octet literal exceeds size limit");
                Kind::Literal(Value::octet(bytes))
            } else if c == '/' && self.reserved && self.expect_operand {
                self.bump();
                let mut pattern = String::new();
                loop {
                    let ch = self
                        .bump()
                        .ok_or_else(|| anyhow::anyhow!("unterminated regular expression"))?;
                    if ch == '/' {
                        break;
                    }
                    if ch == '\\' {
                        pattern.push(ch);
                        pattern.push(self.bump().ok_or_else(|| {
                            anyhow::anyhow!("truncated regular expression escape")
                        })?);
                    } else {
                        pattern.push(ch);
                    }
                }
                let mut flags = String::new();
                while self.peek().is_some_and(|c| c.is_ascii_lowercase()) {
                    flags.push(self.bump().unwrap());
                }
                Kind::Regex { pattern, flags }
            } else if is_ident_start(c) {
                let start = self.pos;
                while self.peek().is_some_and(is_ident_continue) {
                    self.bump();
                }
                match &self.source[start..self.pos] {
                    s if !self.reserved => Kind::Name(s.into()),
                    "void" => Kind::Literal(Value::Void),
                    "true" => Kind::Literal(Value::Integer(1)),
                    "false" => Kind::Literal(Value::Integer(0)),
                    "null" => Kind::Literal(Value::NULL),
                    "NaN" => Kind::Literal(Value::Real(f64::NAN)),
                    "Infinity" => Kind::Literal(Value::Real(f64::INFINITY)),
                    s => Kind::Name(s.into()),
                }
            } else if c.is_ascii_digit()
                || (c == '.'
                    && self.source[self.pos + 1..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit()))
            {
                let start = self.pos;
                self.bump();
                if c == '0'
                    && self
                        .peek()
                        .is_some_and(|c| matches!(c, 'x' | 'X' | 'b' | 'B'))
                {
                    let radix = if matches!(self.bump(), Some('x' | 'X')) {
                        16
                    } else {
                        2
                    };
                    while self.peek().is_some_and(|c| c.is_digit(radix)) {
                        self.bump();
                    }
                    ensure!(
                        radix == 16 || !matches!(self.peek(), Some('.' | 'p' | 'P')),
                        "binary real literals are not implemented"
                    );
                    if self.peek() == Some('.') {
                        self.bump();
                        while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                            self.bump();
                        }
                    }
                    if self.peek().is_some_and(|c| c == 'p' || c == 'P') {
                        self.bump();
                        if self.peek().is_some_and(|c| c == '+' || c == '-') {
                            self.bump();
                        }
                        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                            self.bump();
                        }
                    }
                } else {
                    while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        self.bump();
                    }
                    if self.peek() == Some('.') {
                        self.bump();
                        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                            self.bump();
                        }
                    }
                    if self.peek().is_some_and(|c| c == 'e' || c == 'E') {
                        self.bump();
                        if self.peek().is_some_and(|c| c == '+' || c == '-') {
                            self.bump();
                        }
                        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                            self.bump();
                        }
                    }
                }
                Kind::Literal(crate::value::parse_number(&self.source[start..self.pos]))
            } else if c == '\'' || c == '"' {
                self.bump();
                let mut units = Vec::new();
                loop {
                    let ch = self
                        .bump()
                        .ok_or_else(|| anyhow::anyhow!("unterminated TJS string"))?;
                    if ch == c {
                        // Upstream joins only matching quotes separated by whitespace.
                        // A comment or a different delimiter ends the literal.
                        let remaining = &self.source[self.pos..];
                        let trimmed = remaining.trim_start_matches(is_tjs_space);
                        if trimmed.starts_with(c) {
                            let next = self.pos + remaining.len() - trimmed.len();
                            while self.pos < next {
                                self.bump();
                            }
                            self.bump();
                            continue;
                        }
                        break;
                    }
                    if ch == '\\' {
                        units.extend(self.escape()?);
                    } else {
                        units.extend(ch.encode_utf16(&mut [0; 2]).iter().copied());
                    }
                }
                Kind::Literal(Value::from_utf16(units))
            } else {
                let rest = &self.source[self.pos..];
                let sym: Option<&'static str> = match c {
                    '{' => Some("{"),
                    '}' => Some("}"),
                    '[' => Some("["),
                    ']' => Some("]"),
                    '(' => Some("("),
                    ')' => Some(")"),
                    ';' => Some(";"),
                    ',' => Some(","),
                    '?' => Some("?"),
                    ':' => Some(":"),
                    '~' => Some("~"),
                    '@' => Some("@"),
                    '#' => Some("#"),
                    '$' => Some("$"),
                    '>' => Some(
                        [">>>=", ">>>", ">>=", ">>", ">="]
                            .into_iter()
                            .find(|op| rest.starts_with(op))
                            .unwrap_or(">"),
                    ),
                    '<' => Some(
                        ["<->", "<<=", "<<", "<=", "<%"]
                            .into_iter()
                            .find(|op| rest.starts_with(op))
                            .unwrap_or("<"),
                    ),
                    '=' => Some(
                        ["===", "==", "=>"]
                            .into_iter()
                            .find(|op| rest.starts_with(op))
                            .unwrap_or("="),
                    ),
                    '!' => Some(
                        ["!==", "!="]
                            .into_iter()
                            .find(|op| rest.starts_with(op))
                            .unwrap_or("!"),
                    ),
                    '&' => Some(
                        ["&&=", "&&", "&="]
                            .into_iter()
                            .find(|op| rest.starts_with(op))
                            .unwrap_or("&"),
                    ),
                    '|' => Some(
                        ["||=", "||", "|="]
                            .into_iter()
                            .find(|op| rest.starts_with(op))
                            .unwrap_or("|"),
                    ),
                    '+' => Some(
                        ["++", "+="]
                            .into_iter()
                            .find(|op| rest.starts_with(op))
                            .unwrap_or("+"),
                    ),
                    '-' => Some(
                        ["--", "-="]
                            .into_iter()
                            .find(|op| rest.starts_with(op))
                            .unwrap_or("-"),
                    ),
                    '%' => Some(
                        ["%[", "%>", "%="]
                            .into_iter()
                            .find(|op| rest.starts_with(op))
                            .unwrap_or("%"),
                    ),
                    '.' => Some(if rest.starts_with("...") { "..." } else { "." }),
                    '*' => Some(if rest.starts_with("*=") { "*=" } else { "*" }),
                    '/' => Some(if rest.starts_with("/=") { "/=" } else { "/" }),
                    '\\' => Some(if rest.starts_with("\\=") { "\\=" } else { "\\" }),
                    '^' => Some(if rest.starts_with("^=") { "^=" } else { "^" }),
                    _ => None,
                };
                if let Some(op) = sym {
                    for _ in 0..op.len() {
                        self.bump();
                    }
                    // Upstream lexes the fat arrow as the comma token,
                    // including in arrays, arguments and declarations.
                    Kind::Symbol(if op == "=>" { "," } else { op })
                } else {
                    bail!("unsupported TJS character {c:?}")
                }
            };
        Ok(Token { kind, location })
    }
}
pub fn lex(storage: &str, source: &str) -> Result<Vec<Token>> {
    lex_with_preprocessor(storage, source, &mut Preprocessor::default())
}
pub fn lex_with_preprocessor(
    storage: &str,
    source: &str,
    state: &mut Preprocessor,
) -> Result<Vec<Token>> {
    lex_inner(storage, source, Some(state), true)
}
pub(crate) fn lex_pp(source: &str) -> Result<Vec<Token>> {
    lex_inner("<preprocessor>", source, None, false)
}
fn lex_inner(
    storage: &str,
    source: &str,
    preprocessor: Option<&mut Preprocessor>,
    reserved: bool,
) -> Result<Vec<Token>> {
    let mut lexer = Lexer {
        source,
        pos: 0,
        line: 1,
        column: 1,
        pending: VecDeque::new(),
        interpolation_depth: 0,
        preprocessor,
        conditionals: vec![],
        reserved,
        expect_operand: true,
        last_was_control: false,
        control_parentheses: vec![],
    };
    let mut result = Vec::new();
    let mut done = false;
    while !done {
        let token = lexer
            .next()
            .map_err(|e| anyhow::anyhow!("{storage}:{}:{}: {e}", lexer.line, lexer.column))?;
        done = token.kind == Kind::Eof;
        result.push(token);
        ensure!(result.len() <= 1_000_000, "TJS token budget exceeded");
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn comments_and_utf16() {
        let t = lex("t", "/* a /* b */ */\n'\\xd800' // x\n42").unwrap();
        assert_eq!(t[0].kind, Kind::Literal(Value::from_utf16(vec![0xd800])));
        assert_eq!(t[0].location.line, 2);
        assert_eq!(t[1].location.line, 3);
    }
    #[test]
    fn malformed() {
        for s in ["'bad", "/* missing"] {
            assert!(lex("t", s).is_err());
        }
    }
    #[test]
    fn non_ascii_symbol_identifiers() {
        let t = lex("t", "kag.tagHandlers.― = function() { return 1; };").unwrap();
        assert_eq!(t[4].kind, Kind::Name("―".into()));
        let t2 = lex("t", "a―1 + ☆♪").unwrap();
        assert_eq!(t2[0].kind, Kind::Name("a―1".into()));
        assert_eq!(t2[2].kind, Kind::Name("☆♪".into()));
    }
}
