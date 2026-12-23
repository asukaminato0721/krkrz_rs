//! TJS string.escape() and saveStruct quoting, following tTJSString::EscapeC.
use crate::{Value, unsupported};
use anyhow::Result;

pub(crate) fn escape_into(
    units: &[u16],
    full: bool,
    output: &mut Vec<u16>,
    mut budget: Option<&mut u64>,
) -> Result<()> {
    let mut hex = false;
    for &unit in units.iter().take_while(|unit| **unit != 0) {
        if let Some(b) = budget.as_deref_mut() {
            *b = b
                .checked_sub(1)
                .ok_or_else(|| unsupported("String.escape execution budget exceeded"))?;
        }
        let short = match unit {
            92 => Some(b'\\'),
            34 => Some(b'"'),
            7 if full => Some(b'a'),
            8 if full => Some(b'b'),
            12 if full => Some(b'f'),
            10 if full => Some(b'n'),
            13 if full => Some(b'r'),
            9 if full => Some(b't'),
            11 if full => Some(b'v'),
            39 if full => Some(b'\''),
            _ => None,
        };
        if let Some(short) = short {
            output.extend([b'\\' as u16, short as u16]);
            hex = false;
        } else if full && (unit < 32 || hex && matches!(unit, 48..=57 | 65..=70 | 97..=102)) {
            // Escape following hex digits too, so the lexer cannot absorb them
            // into the preceding variable-length hexadecimal escape.
            const DIGITS: &[u8] = b"0123456789abcdef";
            output.extend([
                b'\\' as u16,
                b'x' as u16,
                DIGITS[(unit >> 4) as usize] as u16,
                DIGITS[(unit & 15) as usize] as u16,
            ]);
            hex = true;
        } else {
            output.push(unit);
            hex = false;
        }
        if output.len() > 32_000_000 {
            return Err(unsupported("escaped string exceeds limit"));
        }
    }
    Ok(())
}

pub(crate) fn escape(units: &[u16], budget: &mut u64) -> Result<Value> {
    let mut output = Vec::with_capacity(units.len());
    escape_into(units, true, &mut output, Some(budget))?;
    Ok(Value::from_utf16(output))
}
