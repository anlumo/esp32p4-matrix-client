//! Encrypts the frames between the callers, so that the server cannot listen
//! (`FrameCryptor.ts` in client-sdk-js). The server and the packets need the first bytes
//! of a frame, which stay readable but cannot be changed.
//!
//! readable bytes | encrypted rest | checksum (16) | nonce (12) | 12 | index of the key

use std::collections::HashMap;

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce, Tag};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::h264;

const SALT: &[u8] = b"LKFrameEncryptionKey";
const NONCE: usize = 12;
const TAG: usize = 16;
const NONCE_U8: u8 = NONCE as u8;
/// The length of the nonce and the index of the key.
const TRAILER: usize = 2;

/// The keys of one sender. More than `p4m_rtc::keys` remembers.
const MAX_KEYS: usize = 8;
const MAX_SENDERS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Opus,
    Vp8,
    H264,
}

impl Codec {
    /// How many bytes of an encrypted frame are readable.
    fn readable(self, frame: &[u8]) -> Option<usize> {
        let readable = match self {
            Self::Opus => 1,
            // The header, which is longer for a picture that stands for itself.
            Self::Vp8 if frame.first()? & 1 == 0 => 10,
            Self::Vp8 => 3,
            Self::H264 => h264::readable(frame)?,
        };
        Some(readable.min(frame.len()))
    }
}

/// What the frames are encrypted with, made from the 32 bytes that the callers exchange.
fn cipher(key: &[u8]) -> Aes128Gcm {
    let mut derived = Zeroizing::new([0; 16]);
    let hkdf = Hkdf::<Sha256>::new(Some(SALT), key);
    hkdf.expand(&[0; 128], &mut *derived).expect("not too long");
    Aes128Gcm::new_from_slice(&*derived).expect("the right length")
}

/// Encrypts all that we send.
pub struct Encryptor {
    key: Option<(u8, Aes128Gcm)>,
    /// Random, for the case that the same key is used after joining again.
    prefix: [u8; NONCE - 4],
    /// Must not repeat with the same key. Enough for years.
    count: u32,
}

impl Encryptor {
    #[expect(clippy::new_without_default, reason = "it is random")]
    pub fn new() -> Self {
        let mut prefix = [0; NONCE - 4];
        getrandom::fill(&mut prefix).expect("no random numbers");
        Self {
            key: None,
            prefix,
            count: 0,
        }
    }

    pub fn set_key(&mut self, index: u8, key: &[u8]) {
        self.key = Some((index, cipher(key)));
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// `None` without a key, and if a video has no picture in it.
    pub fn encrypt(&mut self, codec: Codec, frame: &[u8]) -> Option<Vec<u8>> {
        if codec != Codec::H264 {
            let readable = codec.readable(frame)?;
            let mut out = Vec::with_capacity(frame.len() + TAG + NONCE + TRAILER);
            out.extend_from_slice(frame);
            self.seal(&mut out, readable)?;
            return Some(out);
        }
        let (mut out, readable) = h264::prepare(frame)?;
        let slice = readable - out[..readable].len().min(2);
        let settings = h264::settings_used(&out[slice..]);
        let plain = settings.map(|_| out[readable..].to_vec());
        // The number of the settings can be in the encrypted part. Try until it looks
        // right by chance, which is one of two times.
        for _ in 0..16 {
            self.seal(&mut out, readable)?;
            h264::escape(&mut out, readable);
            let Some(plain) = &plain else {
                break;
            };
            if h264::settings_used(&out[slice..]) == settings {
                break;
            }
            out.truncate(readable);
            out.extend_from_slice(plain);
        }
        Some(out)
    }

    fn seal(&mut self, frame: &mut Vec<u8>, readable: usize) -> Option<()> {
        let (index, cipher) = self.key.as_ref()?;
        self.count = self.count.checked_add(1)?;
        let mut nonce = [0; NONCE];
        nonce[..NONCE - 4].copy_from_slice(&self.prefix);
        nonce[NONCE - 4..].copy_from_slice(&self.count.to_be_bytes());
        let (header, rest) = frame.split_at_mut(readable);
        let tag = cipher.encrypt_inout_detached(&Nonce::from(nonce), header, rest.into());
        frame.extend_from_slice(&tag.ok()?);
        frame.extend_from_slice(&nonce);
        frame.extend([NONCE as u8, *index]);
        Some(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreadable {
    /// The key with this index has not arrived.
    NoKey(u8),
    /// Another key, or not encrypted, or changed on the way.
    Wrong,
}

/// The keys of the others by their identity on the server.
#[derive(Default)]
pub struct Decryptor(HashMap<String, Vec<(u8, Aes128Gcm)>>);

impl Decryptor {
    pub fn set_key(&mut self, identity: &str, index: u8, key: &[u8]) {
        if !self.0.contains_key(identity) && self.0.len() >= MAX_SENDERS {
            // Somebody floods us. Those who are here keep their keys.
            return;
        }
        let keys = self.0.entry(identity.into()).or_default();
        keys.retain(|(i, _)| *i != index);
        if keys.len() == MAX_KEYS {
            keys.remove(0);
        }
        keys.push((index, cipher(key)));
    }

    pub fn decrypt(
        &self,
        identity: &str,
        codec: Codec,
        frame: &[u8],
    ) -> Result<Vec<u8>, Unreadable> {
        let readable = codec.readable(frame).ok_or(Unreadable::Wrong)?;
        let mut out = frame.to_vec();
        if codec == Codec::H264 {
            h264::unescape(&mut out, readable);
        }
        let Some((rest, [NONCE_U8, index])) = out.split_last_chunk::<TRAILER>() else {
            return Err(Unreadable::Wrong);
        };
        let index = *index;
        let nonce = rest.split_last_chunk::<NONCE>();
        let (rest, nonce) = nonce.ok_or(Unreadable::Wrong)?;
        let (rest, tag) = rest.split_last_chunk::<TAG>().ok_or(Unreadable::Wrong)?;
        let (length, nonce, tag) = (rest.len(), Nonce::from(*nonce), Tag::from(*tag));
        if length < readable {
            return Err(Unreadable::Wrong);
        }
        let keys = self.0.get(identity).into_iter().flatten();
        let mut keys = keys.filter(|(i, _)| *i == index);
        let (_, cipher) = keys.next().ok_or(Unreadable::NoKey(index))?;
        out.truncate(length);
        let (header, rest) = out.split_at_mut(readable);
        let done = cipher.decrypt_inout_detached(&nonce, header, rest.into(), &tag);
        done.map_err(|_| Unreadable::Wrong)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];

    fn both() -> (Encryptor, Decryptor) {
        let (mut encryptor, mut decryptor) = (Encryptor::new(), Decryptor::default());
        encryptor.set_key(3, &KEY);
        decryptor.set_key("anna", 3, &KEY);
        (encryptor, decryptor)
    }

    #[test]
    fn we_read_what_browsers_write() {
        // Made with the functions of the browser, as client-sdk-js uses them.
        let frame = "78b9d4edf943cefe7599987e1575f545bfe2434a7230ef7c66f50be22dbfa0a1a2a3a4a5a6a7a8a9aaab0c07";
        let byte = |i| u8::from_str_radix(&frame[i..i + 2], 16).unwrap();
        let frame: Vec<u8> = (0..frame.len()).step_by(2).map(byte).collect();
        let key: Vec<u8> = (0..32).collect();
        let mut decryptor = Decryptor::default();
        decryptor.set_key("anna", 7, &key);
        let plain = decryptor.decrypt("anna", Codec::Opus, &frame);
        assert_eq!(plain.unwrap(), b"xHello Element");
    }

    #[test]
    fn there_and_back() {
        let (mut encryptor, decryptor) = both();
        let key_frame: Vec<u8> = (0..200).map(|i| i & 0xfe).collect();
        let other_frame: Vec<u8> = (1..200).collect();
        for (codec, frame, readable) in [
            (Codec::Opus, &other_frame, 1),
            (Codec::Vp8, &key_frame, 10),
            (Codec::Vp8, &other_frame, 3),
            // Silence can be this short.
            (Codec::Opus, &vec![0xf8], 1),
        ] {
            let sent = encryptor.encrypt(codec, frame).unwrap();
            assert_eq!(sent.len(), frame.len() + 30);
            assert_eq!(sent[..readable], frame[..readable]);
            assert_eq!(decryptor.decrypt("anna", codec, &sent).unwrap(), *frame);
        }
    }

    #[test]
    fn h264_can_be_sent_in_packets() {
        let (mut encryptor, decryptor) = both();
        // In 300 tries there are enough cases of 00 00 01 in what comes out.
        for i in 0..300_u32 {
            let mut slice = vec![0x65, 0x88, 0x84, 0];
            slice.extend((0..3000_u32).map(|n| ((n * i) >> 3) as u8 | 1));
            let frame = h264::tests::frame(&slice);
            let sent = encryptor.encrypt(Codec::H264, &frame).unwrap();
            let readable = Codec::H264.readable(&sent).unwrap();
            assert_eq!(h264::settings_used(&sent[readable - 2..]), Some(0));
            assert!(
                !sent[readable..]
                    .windows(3)
                    .any(|w| w[..2] == [0, 0] && w[2] < 3)
            );
            let got = decryptor.decrypt("anna", Codec::H264, &sent).unwrap();
            assert_eq!(got, h264::prepare(&frame).unwrap().0);
            assert!(got.ends_with(&slice));
        }
    }

    #[test]
    fn nonces_do_not_repeat() {
        let (mut encryptor, _) = both();
        let mut nonce = || {
            let sent = encryptor.encrypt(Codec::Opus, &[1, 2]).unwrap();
            sent[sent.len() - 14..sent.len() - 2].to_vec()
        };
        assert!(nonce() != nonce());
        assert!(Encryptor::new().prefix != Encryptor::new().prefix);
    }

    #[test]
    fn keys_change() {
        let (mut encryptor, mut decryptor) = both();
        let old = encryptor.encrypt(Codec::Opus, &[1, 2, 3]).unwrap();
        encryptor.set_key(4, &[8; 32]);
        let new = encryptor.encrypt(Codec::Opus, &[1, 2, 3]).unwrap();
        let read = |d: &Decryptor, frame: &[u8]| d.decrypt("anna", Codec::Opus, frame);
        assert_eq!(read(&decryptor, &new), Err(Unreadable::NoKey(4)));
        decryptor.set_key("anna", 4, &[8; 32]);
        // The last packets with the old one are still on their way.
        assert!(read(&decryptor, &old).is_ok() && read(&decryptor, &new).is_ok());
        for index in 5..5 + MAX_KEYS as u8 {
            decryptor.set_key("anna", index, &KEY);
        }
        assert_eq!(read(&decryptor, &old), Err(Unreadable::NoKey(3)));
    }

    #[test]
    fn nothing_leaves_without_a_key() {
        for codec in [Codec::Opus, Codec::Vp8, Codec::H264] {
            let frame = h264::tests::frame(&[0x65, 0x88, 0x84]);
            assert!(Encryptor::new().encrypt(codec, &frame).is_none());
        }
    }

    #[test]
    fn changed_or_plain_frames_are_not_read() {
        let (mut encryptor, decryptor) = both();
        let sent = encryptor.encrypt(Codec::Opus, &[1, 2, 3, 4]).unwrap();
        for at in 0..sent.len() {
            let mut changed = sent.clone();
            changed[at] ^= 0x10;
            assert!(decryptor.decrypt("anna", Codec::Opus, &changed).is_err());
        }
        for length in 0..sent.len() {
            for codec in [Codec::Opus, Codec::Vp8, Codec::H264] {
                assert!(decryptor.decrypt("anna", codec, &sent[..length]).is_err());
            }
        }
        let ben = decryptor.decrypt("ben", Codec::Opus, &sent);
        assert_eq!(ben, Err(Unreadable::NoKey(3)));
    }
}
