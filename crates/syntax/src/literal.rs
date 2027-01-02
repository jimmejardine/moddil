//! What the tokens of text literals stand for: `"…"` with its escapes, raw `r#"…"#`, dedented
//! `"""` blocks, and `'c'`.

/// The text of a string literal token.
///
/// # Errors
///
/// Why it is none.
pub fn string_value(tok: &str) -> Result<String, String> {
    let (raw, rest) = match tok.strip_prefix('r') {
        Some(r) => (true, r),
        None => (false, tok),
    };
    if let Some(block) = rest.strip_prefix("\"\"\"") {
        return block_value(block.strip_suffix("\"\"\"").unwrap_or(block), raw);
    }
    if raw {
        let hashes = rest.len() - rest.trim_start_matches('#').len();
        let inner = rest[hashes..]
            .strip_suffix(&rest[..hashes])
            .and_then(|s| s.strip_prefix('"'))
            .and_then(|s| s.strip_suffix('"'))
            .ok_or("an unterminated raw string")?;
        return Ok(inner.replace("\r\n", "\n"));
    }
    let inner = rest
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or("an unterminated string")?;
    unescape(inner)
}

/// The value of a `char` literal token.
///
/// # Errors
///
/// Why it is none.
pub fn char_value(tok: &str) -> Result<char, String> {
    let inner = tok
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .ok_or("an unterminated character")?;
    let s = unescape(inner)?;
    let mut cs = s.chars();
    match (cs.next(), cs.next()) {
        (Some(c), None) => Ok(c),
        _ => Err("a character literal holds one character".to_string()),
    }
}

/// `s` with its escapes processed: `\n`, `\r`, `\t`, `\\`, `\0`, `\'`, `\"`, `\s` (a space,
/// which a block keeps at the end of a line), `\x7F`, `\u{…}`, and a `\` before a line break
/// (which skips the break and the next line's indentation).
///
/// # Errors
///
/// What is no escape.
pub fn unescape(s: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut cs = s.chars().peekable();
    while let Some(c) = cs.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match cs.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('0') => out.push('\0'),
            Some('\'') => out.push('\''),
            Some('"') => out.push('"'),
            Some('s') => out.push(' '),
            Some('x') => {
                let h: String = cs.by_ref().take(2).collect();
                match u8::from_str_radix(&h, 16) {
                    Ok(v) if v <= 0x7F => out.push(v as char),
                    _ => {
                        return Err(format!(
                            "`\\x{h}` is not an ASCII character (`\\x00` to `\\x7F`)"
                        ));
                    }
                }
            }
            Some('u') => {
                if cs.next() != Some('{') {
                    return Err("`\\u` is written `\\u{…}`".to_string());
                }
                let h: String = cs.by_ref().take_while(|&c| c != '}').collect();
                let h = h.replace('_', "");
                match u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                    Some(c) => out.push(c),
                    None => return Err(format!("`\\u{{{h}}}` is not a Unicode scalar value")),
                }
            }
            Some('\n') => {
                while cs.peek().is_some_and(|c| c.is_whitespace()) {
                    cs.next();
                }
            }
            Some('\r') if cs.peek() == Some(&'\n') => {
                cs.next();
                while cs.peek().is_some_and(|c| c.is_whitespace()) {
                    cs.next();
                }
            }
            Some(other) => return Err(format!("`\\{other}` is not an escape")),
            None => return Err("a `\\` at the end of the string".to_string()),
        }
    }
    Ok(out)
}

/// A dedented block's text (`text.md`: Literals): from the line after the opening quotes to the
/// line of the closing ones, whose indentation is taken from every line.
///
/// # Errors
///
/// Why it is no such block.
pub fn block_value(body: &str, raw: bool) -> Result<String, String> {
    let body = body.replace("\r\n", "\n");
    let body = body
        .strip_prefix('\n')
        .ok_or("a `\"\"\"` block starts on the next line")?;
    let (lines, last) = match body.rfind('\n') {
        Some(i) => (&body[..i], &body[i + 1..]),
        None => ("", body),
    };
    if !last.chars().all(|c| c == ' ' || c == '\t') {
        return Err("the closing `\"\"\"` of a block is on a line of its own".to_string());
    }
    let indent = last;
    let mut out = String::new();
    if body.find('\n').is_none() {
        return Ok(out);
    }
    for line in lines.split('\n') {
        if line.chars().all(|c| c == ' ' || c == '\t') {
            out.push('\n');
            continue;
        }
        let Some(rest) = line.strip_prefix(indent) else {
            let lead: String = line
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            return Err(if lead.len() >= indent.len() {
                "a block mixes tabs and spaces in its indentation".to_string()
            } else {
                "a line of a block is indented less than its closing `\"\"\"`".to_string()
            });
        };
        let rest = rest.trim_end_matches([' ', '\t']);
        if raw {
            out.push_str(rest);
        } else {
            out.push_str(&unescape(rest)?);
        }
        out.push('\n');
    }
    Ok(out)
}
