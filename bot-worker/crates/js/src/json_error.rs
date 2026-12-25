//! The text of a `JSON.parse` failure. It reaches the chat ("Board error:
//! Unexpected token …"), so it is found the way V8 finds it.

/// The message V8 gives for this text; `None` when it would accept it.
pub(crate) fn explain(text: &str) -> Option<String> {
    Scanner { text: text.encode_utf16().collect(), at: 0 }.document().err()
}

const OBJECT_START: &str = "Expected property name or '}'";
const NEXT_PROPERTY: &str = "Expected double-quoted property name";
const COLON: &str = "Expected ':' after property name";
const AFTER_PROPERTY: &str = "Expected ',' or '}' after property value";
const AFTER_ELEMENT: &str = "Expected ',' or ']' after array element";

/// Finds the first error the way V8's parser does. Positions are UTF-16 units.
struct Scanner {
    text: Vec<u16>,
    at: usize,
}

type Step<T = ()> = Result<T, String>;

impl Scanner {
    fn peek(&self) -> Option<char> {
        let unit = *self.text.get(self.at)?;
        Some(char::from_u32(u32::from(unit)).unwrap_or('\u{fffd}'))
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.at += 1;
        }
    }

    fn fail<T>(&self, message: &str) -> Step<T> {
        Err(format!("{message} in {}", self.place()))
    }

    fn place(&self) -> String {
        let (mut line, mut start) = (1, 0);
        for index in 0..self.at.min(self.text.len()) {
            let unit = self.text[index];
            let newline = unit == 10 || (unit == 13 && !(index + 1 < self.at && self.text.get(index + 1) == Some(&10)));
            if newline {
                line += 1;
                start = index + 1;
            }
        }
        format!("JSON at position {} (line {line} column {})", self.at, self.at - start + 1)
    }

    fn unexpected<T>(&self) -> Step<T> {
        const AROUND: usize = 10;
        let Some(token) = self.peek() else {
            return Err("Unexpected end of JSON input".to_owned());
        };
        let length = self.text.len();
        let whole = String::from_utf16_lossy(&self.text);
        if matches!(whole.as_str(), "undefined" | "NaN" | "Infinity" | "[object Object]") {
            return Err(format!("\"{whole}\" is not valid JSON"));
        }
        if token.is_ascii_digit() || token == '-' {
            return self.fail("Unexpected number");
        }
        if token == '"' {
            return self.fail("Unexpected string");
        }
        if length <= AROUND * 2 {
            return Err(format!("Unexpected token '{token}', \"{whole}\" is not valid JSON"));
        }
        let (from, before) = if self.at < AROUND { (0, "") } else { (self.at - AROUND, "...") };
        let (to, after) = if self.at < AROUND || self.at < length - AROUND { (self.at + AROUND, "...") } else { (length, "") };
        let part = String::from_utf16_lossy(&self.text[from..to]);
        Err(format!("Unexpected token '{token}', {before}\"{part}\"{after} is not valid JSON"))
    }

    fn document(&mut self) -> Step {
        self.values()?;
        self.space();
        if self.at < self.text.len() {
            return Err(format!("Unexpected non-whitespace character after {}", self.place()));
        }
        Ok(())
    }

    fn property(&mut self, message: &str) -> Step {
        self.space();
        if self.peek() != Some('"') {
            return self.fail(message);
        }
        self.string()?;
        self.space();
        if self.peek() != Some(':') {
            return self.fail(COLON);
        }
        self.at += 1;
        Ok(())
    }

    /// Not recursive, so that deep nesting cannot exhaust the stack.
    fn values(&mut self) -> Step {
        let mut open: Vec<char> = Vec::new();
        loop {
            self.space();
            match self.peek() {
                Some('{') => {
                    self.at += 1;
                    self.space();
                    if self.peek() == Some('}') {
                        self.at += 1;
                    } else {
                        self.property(OBJECT_START)?;
                        open.push('}');
                        continue;
                    }
                }
                Some('[') => {
                    self.at += 1;
                    self.space();
                    if self.peek() == Some(']') {
                        self.at += 1;
                    } else {
                        open.push(']');
                        continue;
                    }
                }
                Some('"') => self.string()?,
                Some('-' | '0'..='9') => self.number()?,
                Some('t') => self.literal("true")?,
                Some('f') => self.literal("false")?,
                Some('n') => self.literal("null")?,
                _ => return self.unexpected(),
            }
            loop {
                let Some(end) = open.last().copied() else { return Ok(()) };
                self.space();
                if self.peek() == Some(',') {
                    self.at += 1;
                    if end == '}' {
                        self.property(NEXT_PROPERTY)?;
                    }
                    break;
                }
                if self.peek() != Some(end) {
                    return self.fail(if end == '}' { AFTER_PROPERTY } else { AFTER_ELEMENT });
                }
                self.at += 1;
                open.pop();
            }
        }
    }

    fn literal(&mut self, word: &str) -> Step {
        for expected in word.chars() {
            if self.peek() != Some(expected) {
                return self.unexpected();
            }
            self.at += 1;
        }
        Ok(())
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while matches!(self.peek(), Some('0'..='9')) {
            self.at += 1;
        }
        self.at - start
    }

    fn number(&mut self) -> Step {
        if self.peek() == Some('-') {
            self.at += 1;
            if !matches!(self.peek(), Some('0'..='9')) {
                return self.fail("No number after minus sign");
            }
        }
        if self.peek() == Some('0') {
            self.at += 1;
            if matches!(self.peek(), Some('0'..='9')) {
                return self.fail("Unexpected number");
            }
        } else {
            self.digits();
        }
        if self.peek() == Some('.') {
            self.at += 1;
            if self.digits() == 0 {
                return self.fail("Unterminated fractional number");
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.at += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.at += 1;
            }
            if self.digits() == 0 {
                return self.fail("Exponent part is missing a number");
            }
        }
        Ok(())
    }

    fn string(&mut self) -> Step {
        self.at += 1;
        loop {
            match self.peek() {
                None => return self.fail("Unterminated string"),
                Some('"') => {
                    self.at += 1;
                    return Ok(());
                }
                Some('\\') => {
                    self.at += 1;
                    match self.peek() {
                        None => return self.unexpected(),
                        Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => self.at += 1,
                        Some('u') => {
                            self.at += 1;
                            for _ in 0..4 {
                                if !self.peek().is_some_and(|digit| digit.is_ascii_hexdigit()) {
                                    return self.fail("Bad Unicode escape");
                                }
                                self.at += 1;
                            }
                        }
                        Some(wide) if wide as u32 > 0xff => return self.unexpected(),
                        Some(_) => return self.fail("Bad escaped character"),
                    }
                }
                Some(control) if (control as u32) < 0x20 => {
                    return self.fail("Bad control character in string literal");
                }
                Some(_) => self.at += 1,
            }
        }
    }
}
