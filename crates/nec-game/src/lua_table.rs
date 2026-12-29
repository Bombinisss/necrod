//! A reader for the **data** in a Lua file: table constructors with string,
//! number, boolean and nested-table values. It never executes anything. The loot
//! tables (`media/lua/server/Items/*.lua`) are plain data, so this is enough;
//! dotted data references can be resolved by their caller. Expressions such
//! as function calls come out as `Nil`.

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Nil,
    Bool(bool),
    Number(f64),
    Str(String),
    Reference(String),
    Table(Table),
}

/// A table constructor: positional entries and named ones, each in file order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Table {
    /// `{ a, b }` style entries.
    pub array: Vec<Value>,
    /// `{ k = v }` and `{ ["k"] = v }` entries, in file order. Order matters: it
    /// is the order the reference iterates a distribution's items and rooms.
    pub fields: Vec<(String, Value)>,
}

impl Table {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn table(&self, key: &str) -> Option<&Table> {
        match self.get(key) {
            Some(Value::Table(table)) => Some(table),
            _ => None,
        }
    }

    pub fn number(&self, key: &str) -> Option<f64> {
        match self.get(key) {
            Some(Value::Number(number)) => Some(*number),
            _ => None,
        }
    }

    pub fn boolean(&self, key: &str) -> Option<bool> {
        match self.get(key) {
            Some(Value::Bool(flag)) => Some(*flag),
            _ => None,
        }
    }

    pub fn string(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(Value::Str(text)) => Some(text),
            _ => None,
        }
    }
}

/// The table that follows `marker` (for example `ProceduralDistributions.list =`
/// or `local distributionTable =`) in `source`.
pub fn table_after(source: &str, marker: &str) -> Option<Table> {
    let at = source.find(marker)? + marker.len();
    let mut parser = Parser {
        bytes: source.as_bytes(),
        at,
    };
    parser.skip_space();
    if parser.peek()? != b'{' {
        return None;
    }
    match parser.value() {
        Value::Table(table) => Some(table),
        _ => None,
    }
}

/// The literal table returned by a data-only Lua file.
pub(crate) fn returned_table(source: &str) -> Option<Table> {
    let mut parser = Parser {
        bytes: source.as_bytes(),
        at: 0,
    };
    loop {
        parser.skip_space();
        match parser.peek()? {
            quote @ (b'\'' | b'"') => {
                parser.string(quote);
            }
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                if parser.word() == "return" {
                    parser.skip_space();
                    if parser.peek() == Some(b'{') {
                        return Some(parser.table());
                    }
                }
            }
            _ => parser.at += 1,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn skip_space(&mut self) {
        loop {
            match self.peek() {
                Some(byte) if byte.is_ascii_whitespace() => self.at += 1,
                Some(b'-') if self.bytes.get(self.at + 1) == Some(&b'-') => {
                    self.at += 2;
                    if self.bytes[self.at..].starts_with(b"[[") {
                        match find(&self.bytes[self.at..], b"]]") {
                            Some(end) => self.at += end + 2,
                            None => self.at = self.bytes.len(),
                        }
                    } else {
                        while let Some(byte) = self.peek() {
                            if byte == b'\n' {
                                break;
                            }
                            self.at += 1;
                        }
                    }
                }
                _ => return,
            }
        }
    }

    fn value(&mut self) -> Value {
        self.skip_space();
        match self.peek() {
            Some(b'{') => Value::Table(self.table()),
            Some(quote @ (b'"' | b'\'')) => Value::Str(self.string(quote)),
            Some(byte) if byte.is_ascii_digit() || byte == b'-' || byte == b'.' => self.number(),
            Some(byte) if byte.is_ascii_alphabetic() || byte == b'_' => {
                let word = self.word();
                match word.as_str() {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    _ => {
                        self.skip_space();
                        if word.contains('.') && matches!(self.peek(), Some(b',' | b';' | b'}')) {
                            return Value::Reference(word);
                        }
                        self.skip_expression();
                        Value::Nil
                    }
                }
            }
            _ => {
                self.skip_expression();
                Value::Nil
            }
        }
    }

    /// Step over something this reader does not model, up to the next `,`, `;`
    /// or `}` at the same nesting level.
    fn skip_expression(&mut self) {
        let mut depth = 0i32;
        while let Some(byte) = self.peek() {
            match byte {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b'{' => depth += 1,
                b'}' if depth == 0 => return,
                b'}' => depth -= 1,
                b',' | b';' if depth == 0 => return,
                b'"' | b'\'' => {
                    self.string(byte);
                    continue;
                }
                _ => {}
            }
            self.at += 1;
        }
    }

    fn table(&mut self) -> Table {
        let mut table = Table::default();
        self.at += 1; // `{`
        loop {
            self.skip_space();
            match self.peek() {
                None => return table,
                Some(b'}') => {
                    self.at += 1;
                    return table;
                }
                Some(b',' | b';') => {
                    self.at += 1;
                }
                Some(b'[') => {
                    // `["key"] = value`
                    self.at += 1;
                    let key = match self.value() {
                        Value::Str(text) => text,
                        Value::Number(number) => number.to_string(),
                        _ => String::new(),
                    };
                    self.skip_space();
                    if self.peek() == Some(b']') {
                        self.at += 1;
                    }
                    self.skip_space();
                    if self.peek() == Some(b'=') {
                        self.at += 1;
                    }
                    let value = self.value();
                    table.fields.push((key, value));
                }
                Some(byte) if byte.is_ascii_alphabetic() || byte == b'_' => {
                    let start = self.at;
                    let word = self.word();
                    self.skip_space();
                    if self.peek() == Some(b'=') && self.bytes.get(self.at + 1) != Some(&b'=') {
                        self.at += 1;
                        let value = self.value();
                        table.fields.push((word, value));
                    } else {
                        // A positional value that starts with a word (`true`, a call).
                        self.at = start;
                        let value = self.value();
                        table.array.push(value);
                    }
                }
                Some(_) => {
                    let value = self.value();
                    table.array.push(value);
                }
            }
        }
    }

    fn word(&mut self) -> String {
        let start = self.at;
        while let Some(byte) = self.peek() {
            if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.' {
                self.at += 1;
            } else {
                break;
            }
        }
        String::from_utf8_lossy(&self.bytes[start..self.at]).into_owned()
    }

    fn string(&mut self, quote: u8) -> String {
        self.at += 1;
        let mut out = Vec::new();
        while let Some(byte) = self.peek() {
            self.at += 1;
            if byte == quote {
                break;
            }
            if byte == b'\\' {
                if let Some(next) = self.peek() {
                    self.at += 1;
                    out.push(match next {
                        b'n' => b'\n',
                        b't' => b'\t',
                        other => other,
                    });
                }
                continue;
            }
            out.push(byte);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn number(&mut self) -> Value {
        let start = self.at;
        while let Some(byte) = self.peek() {
            if byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.at += 1;
            } else {
                break;
            }
        }
        let text = String::from_utf8_lossy(&self.bytes[start..self.at]).into_owned();
        match text.parse::<f64>() {
            Ok(number) => Value::Number(number),
            Err(_) => {
                self.skip_expression();
                Value::Nil
            }
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_and_positional_entries_keep_their_order() {
        let table = table_after(
            r#"x = { a = 1, b = "two", c = true, d = { "p", 3, "q", 4.5 }, ["e f"] = -2 }"#,
            "x =",
        )
        .unwrap();
        assert_eq!(table.number("a"), Some(1.0));
        assert_eq!(table.string("b"), Some("two"));
        assert_eq!(table.boolean("c"), Some(true));
        assert_eq!(table.number("e f"), Some(-2.0));
        let list = table.table("d").unwrap();
        assert_eq!(
            list.array,
            [
                Value::Str("p".into()),
                Value::Number(3.0),
                Value::Str("q".into()),
                Value::Number(4.5)
            ]
        );
        let names: Vec<_> = table.fields.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["a", "b", "c", "d", "e f"]);
    }

    #[test]
    fn comments_are_skipped_and_calls_become_nil() {
        let table = table_after(
            "t = {\n -- a comment, with a } in it\n a = 1, --[[ block }\n ]] b = f(1, {2}), c = 3,\n}",
            "t =",
        )
        .unwrap();
        assert_eq!(table.number("a"), Some(1.0));
        assert_eq!(table.get("b"), Some(&Value::Nil));
        assert_eq!(table.number("c"), Some(3.0), "the call did not swallow c");
    }

    #[test]
    fn strings_may_hold_delimiters_and_escapes() {
        let table = table_after(r#"t = { a = "x,}y", b = 'it\'s' }"#, "t =").unwrap();
        assert_eq!(table.string("a"), Some("x,}y"));
        assert_eq!(table.string("b"), Some("it's"));
    }

    #[test]
    fn a_missing_marker_is_none() {
        assert!(table_after("a = 1", "b =").is_none());
        assert!(table_after("b = 1", "b =").is_none());
    }
}
