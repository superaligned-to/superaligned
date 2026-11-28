use crate::store::port::StoreError;

/// `encodeURIComponent`: the unreserved set is `A-Za-z0-9 - _ . ! ~ * ' ( )`,
/// everything else is UTF-8 bytes percent-escaped with uppercase hex. The
/// locator embeds an id through it, so the bytes are stored data.
#[must_use]
pub fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
        }
    }
    out
}

/// `decodeURIComponent`: percent escapes and literal UTF-8, refusing a stray
/// `%`, bad hex or a byte sequence that is not UTF-8 (the `URIError` cases).
pub fn decode_uri_component(value: &str) -> Result<String, StoreError> {
    let invalid = || StoreError::message("Invalid PostgreSQL memory locator");
    let mut out: Vec<u8> = Vec::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 3 > bytes.len() {
                return Err(invalid());
            }
            let hex = value.get(index + 1..index + 3).ok_or_else(invalid)?;
            let byte = u8::from_str_radix(hex, 16).map_err(|_| invalid())?;
            out.push(byte);
            index += 3;
        } else {
            let character = value.get(index..).ok_or_else(invalid)?;
            let character = character.chars().next().ok_or_else(invalid)?;
            let mut buffer = [0_u8; 4];
            out.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
            index += character.len_utf8();
        }
    }
    String::from_utf8(out).map_err(|_| invalid())
}
