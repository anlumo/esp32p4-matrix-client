//! Makes JSON with binary data smaller for the flash.
//!
//! The SDK writes keys as lists of numbers, which take 3.6 characters per byte. In here
//! such a list is a byte that no text has, its length and the bytes. Everything else
//! stays as it is, so values from before are read as well.

/// Never part of UTF-8.
const LIST: u8 = 0xFF;
/// Shorter ones are not worth it.
const SHORTEST: usize = 4;

pub fn pack(json: &[u8]) -> Vec<u8> {
    let mut packed = Vec::with_capacity(json.len());
    let mut rest = json;
    while let Some((&first, after)) = rest.split_first() {
        if first == b'['
            && let Some((bytes, after)) = list(after)
        {
            packed.push(LIST);
            packed.extend((bytes.len() as u16).to_le_bytes());
            packed.extend(bytes);
            rest = after;
        } else {
            packed.push(first);
            rest = after;
        }
    }
    packed.shrink_to_fit();
    packed
}

/// The numbers up to the end of the list, and what follows. `None` if the list would
/// not come back exactly the same.
fn list(mut rest: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut bytes = Vec::new();
    loop {
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let (number, after) = rest.split_at(digits);
        if digits > 1 && number[0] == b'0' {
            return None;
        }
        bytes.push(std::str::from_utf8(number).ok()?.parse().ok()?);
        let (end, after) = after.split_first()?;
        rest = after;
        match end {
            b',' => {}
            b']' => break,
            _ => return None,
        }
    }
    let fits = (SHORTEST..=usize::from(u16::MAX)).contains(&bytes.len());
    fits.then_some((bytes, rest))
}

pub fn unpack(packed: &[u8]) -> Vec<u8> {
    let mut json = Vec::with_capacity(2 * packed.len());
    let mut rest = packed;
    while let Some((&first, after)) = rest.split_first() {
        rest = after;
        // Damaged ones are not possible, the store has checksums.
        if first == LIST
            && let Some((len, after)) = after.split_at_checked(2)
            && let len = usize::from(u16::from_le_bytes([len[0], len[1]]))
            && let Some((bytes, after)) = after.split_at_checked(len)
        {
            let numbers: Vec<String> = bytes.iter().map(u8::to_string).collect();
            json.push(b'[');
            json.extend(numbers.join(",").as_bytes());
            json.push(b']');
            rest = after;
        } else {
            json.push(first);
        }
    }
    json
}

pub fn is_packed(value: &[u8]) -> bool {
    value.contains(&LIST)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_comes_back_the_same() {
        let long = format!("[{}0]", "255,".repeat(70_000));
        for json in [
            r#"{"key":[1,2,3,4,255,0],"text":"äöü 🎄 [1,2,3,4]"}"#,
            "[[1,2,3,4],[5,6,7,8]]",
            "[[],[1],[1,2,3]]",
            "[1,2,3,256,5]",
            "[1,2,03,4,5]",
            "[1, 2, 3, 4]",
            "[1,2,3,4",
            "[1,2,3,4,",
            "[-1,2,3,4,5.5]",
            "[1,2,3,4,]",
            "",
            &long,
        ] {
            let packed = pack(json.as_bytes());
            assert!(packed.len() <= json.len());
            assert_eq!(unpack(&packed), json.as_bytes());
        }
    }

    #[test]
    fn keys_become_smaller() {
        let packed = pack(b"{\"k\":[10,200,30,255,0,1]}");
        assert_eq!(packed, b"{\"k\":\xff\x06\0\x0a\xc8\x1e\xff\0\x01}");
        assert!(is_packed(&packed) && !is_packed(b"{}"));
    }
}
