use crate::{ServiceError, ServiceResult};

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard padded base64, sufficient for JSON tool responses without adding a
/// runtime dependency.
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied();
        let third = chunk.get(2).copied();
        output.push(BASE64[(first >> 2) as usize] as char);
        output.push(BASE64[(((first & 0b11) << 4) | (second.unwrap_or(0) >> 4)) as usize] as char);
        output.push(match second {
            Some(second) => {
                BASE64[(((second & 0b1111) << 2) | (third.unwrap_or(0) >> 6)) as usize] as char
            }
            None => '=',
        });
        output.push(match third {
            Some(third) => BASE64[(third & 0b11_1111) as usize] as char,
            None => '=',
        });
    }
    output
}

pub fn base64_decode(input: &str) -> ServiceResult<Vec<u8>> {
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if cleaned.len() % 4 != 0 {
        return Err(ServiceError::InvalidInput(
            "invalid base64 length".to_owned(),
        ));
    }
    let mut output = Vec::with_capacity(cleaned.len() / 4 * 3);
    for (chunk_index, chunk) in cleaned.chunks(4).enumerate() {
        let last = chunk_index + 1 == cleaned.len() / 4;
        let a = decode_symbol(chunk[0])?;
        let b = decode_symbol(chunk[1])?;
        let c_pad = chunk[2] == b'=';
        let d_pad = chunk[3] == b'=';
        if c_pad && !d_pad {
            return Err(ServiceError::InvalidInput(
                "invalid base64 padding".to_owned(),
            ));
        }
        if (c_pad || d_pad) && !last {
            return Err(ServiceError::InvalidInput(
                "base64 padding before final block".to_owned(),
            ));
        }
        let c = if c_pad { 0 } else { decode_symbol(chunk[2])? };
        let d = if d_pad { 0 } else { decode_symbol(chunk[3])? };
        output.push((a << 2) | (b >> 4));
        if !c_pad {
            output.push((b << 4) | (c >> 2));
        }
        if !d_pad {
            output.push((c << 6) | d);
        }
    }
    Ok(output)
}

fn decode_symbol(symbol: u8) -> ServiceResult<u8> {
    match symbol {
        b'A'..=b'Z' => Ok(symbol - b'A'),
        b'a'..=b'z' => Ok(symbol - b'a' + 26),
        b'0'..=b'9' => Ok(symbol - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(ServiceError::InvalidInput(
            "invalid base64 character".to_owned(),
        )),
    }
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub fn observation_deep_link(id: &str) -> String {
    format!("thendock://observation/{}", percent_encode(id))
}

pub fn evidence_deep_link(id: &str) -> String {
    format!("thendock://evidence/{}", percent_encode(id))
}

#[cfg(test)]
mod tests {
    use super::{base64_decode, base64_encode};

    #[test]
    fn base64_round_trips_all_padding_lengths() {
        for sample in [b"".as_slice(), b"a", b"ab", b"abc", b"abcd", b"\0\xff\x80"] {
            assert_eq!(base64_decode(&base64_encode(sample)).unwrap(), sample);
        }
    }
}
