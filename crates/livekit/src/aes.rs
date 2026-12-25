//! AES-GCM for the frames and for the packets. In software, or in hardware if there is
//! some: [`use_hardware`].

use std::fmt::Debug;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::OnceLock;

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce, Tag};
use str0m::crypto::{
    AeadAes256GcmCipher, CryptoError, CryptoProvider, SrtpProvider, SupportedAeadAes128Gcm,
    SupportedAeadAes256Gcm, SupportedAes128CmSha1_80,
};

pub const NONCE: usize = 12;
pub const TAG: usize = 16;

/// One key. Both work in place, and `header` is only protected from changes.
pub trait Gcm: Send + Sync + UnwindSafe + RefUnwindSafe {
    fn seal(&mut self, nonce: &[u8; NONCE], header: &[u8], data: &mut [u8]) -> Option<[u8; TAG]>;

    /// Whether the content is what was encrypted. If not, `data` must not be used.
    #[must_use]
    fn open(
        &mut self,
        nonce: &[u8; NONCE],
        header: &[u8],
        data: &mut [u8],
        tag: &[u8; TAG],
    ) -> bool;
}

/// Gets 16 or 32 bytes.
pub type Hardware = fn(key: &[u8]) -> Option<Box<dyn Gcm>>;

static HARDWARE: OnceLock<Hardware> = OnceLock::new();

/// For all keys from now on.
pub fn use_hardware(make: Hardware) {
    let _ = HARDWARE.set(make);
}

macro_rules! software {
    ($cipher:ty) => {
        impl Gcm for $cipher {
            fn seal(
                &mut self,
                nonce: &[u8; NONCE],
                header: &[u8],
                data: &mut [u8],
            ) -> Option<[u8; TAG]> {
                let tag = self.encrypt_inout_detached(&Nonce::from(*nonce), header, data.into());
                tag.ok().map(Into::into)
            }

            fn open(
                &mut self,
                nonce: &[u8; NONCE],
                header: &[u8],
                data: &mut [u8],
                tag: &[u8; TAG],
            ) -> bool {
                let (nonce, tag) = (Nonce::from(*nonce), Tag::from(*tag));
                self.decrypt_inout_detached(&nonce, header, data.into(), &tag)
                    .is_ok()
            }
        }
    };
}
software!(Aes128Gcm);
software!(Aes256Gcm);

/// `key` has 16 or 32 bytes.
pub fn software(key: &[u8]) -> Box<dyn Gcm> {
    match Aes128Gcm::new_from_slice(key) {
        Ok(cipher) => Box::new(cipher),
        Err(_) => Box::new(Aes256Gcm::new_from_slice(key).expect("16 or 32 bytes")),
    }
}

/// The fastest there is.
pub fn gcm(key: &[u8]) -> Box<dyn Gcm> {
    let hardware = HARDWARE.get().and_then(|make| make(key));
    hardware.unwrap_or_else(|| software(key))
}

/// For WebRTC. LiveKit and str0m agree on the one with 256 bits, so only that is ours.
pub(crate) fn provider() -> CryptoProvider {
    let mut provider = str0m_rust_crypto::default_provider();
    provider.srtp_provider = &Packets;
    provider
}

#[derive(Debug)]
struct Packets;

fn others() -> &'static dyn SrtpProvider {
    str0m_rust_crypto::default_provider().srtp_provider
}

impl SrtpProvider for Packets {
    fn aes_128_cm_sha1_80(&self) -> &'static dyn SupportedAes128CmSha1_80 {
        others().aes_128_cm_sha1_80()
    }

    fn aead_aes_128_gcm(&self) -> &'static dyn SupportedAeadAes128Gcm {
        others().aead_aes_128_gcm()
    }

    fn aead_aes_256_gcm(&self) -> &'static dyn SupportedAeadAes256Gcm {
        &Packets
    }

    fn srtp_aes_128_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        others().srtp_aes_128_ecb_round(key, input, output);
    }

    fn srtp_aes_256_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        others().srtp_aes_256_ecb_round(key, input, output);
    }
}

impl SupportedAeadAes256Gcm for Packets {
    fn create_cipher(&self, key: [u8; 32], _encrypt: bool) -> Box<dyn AeadAes256GcmCipher> {
        Box::new(Packet(gcm(&key)))
    }
}

struct Packet(Box<dyn Gcm>);

impl Debug for Packet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Packet")
    }
}

impl AeadAes256GcmCipher for Packet {
    fn encrypt(
        &mut self,
        iv: &[u8; NONCE],
        header: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        let (data, rest) = output.split_at_mut(input.len());
        data.copy_from_slice(input);
        let tag = self.0.seal(iv, header, data);
        let tag = tag.ok_or_else(|| CryptoError::Other("AES failed".into()))?;
        rest[..TAG].copy_from_slice(&tag);
        Ok(())
    }

    fn decrypt(
        &mut self,
        iv: &[u8; NONCE],
        headers: &[&[u8]],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize, CryptoError> {
        let wrong = || CryptoError::Other("a packet that was changed".into());
        let (input, tag) = input.split_last_chunk::<TAG>().ok_or_else(wrong)?;
        let data = &mut output[..input.len()];
        data.copy_from_slice(input);
        let joined;
        let header = match headers {
            [header] => header,
            _ => {
                joined = headers.concat();
                &joined[..]
            }
        };
        if !self.0.open(iv, header, data, tag) {
            data.fill(0);
            return Err(wrong());
        }
        Ok(input.len())
    }
}

/// Whether `make` does the same as the software, with contents and headers of all kinds
/// of lengths.
#[cfg(any(test, feature = "bench"))]
pub fn compare(make: Hardware) -> Result<(), String> {
    let some = |length: usize, factor: usize| -> Vec<u8> {
        (0..length).map(|i| (i * factor + 3) as u8).collect()
    };
    for key in [some(16, 5), some(32, 9)] {
        let mut hardware = make(&key).ok_or("no key")?;
        let mut software = software(&key);
        for length in (0..=70).chain([127, 128, 129, 300, 701, 1187, 1200, 5000, 30_001]) {
            // At different places in the memory.
            for (header, start) in [(12, 0), (20, 1), (1, 7), (0, 32), (33, 3)] {
                let what = format!("{} bytes key, {length} bytes, {header} header", key.len());
                let (nonce, header) = ([length as u8; NONCE], some(header, 11));
                let plain = some(start + length, 7);
                let (mut ours, mut right) = (plain.clone(), plain.clone());
                let tag = hardware.seal(&nonce, &header, &mut ours[start..]);
                let expected = software.seal(&nonce, &header, &mut right[start..]);
                if tag.is_none() || tag != expected || ours != right {
                    return Err(format!("sealed in another way: {what}"));
                }
                let tag = expected.unwrap();
                if !hardware.open(&nonce, &header, &mut ours[start..], &tag) || ours != plain {
                    return Err(format!("cannot be opened: {what}"));
                }
                let mut changed = tag;
                changed[length % TAG] ^= 1;
                if hardware.open(&nonce, &header, &mut right[start..], &changed) {
                    return Err(format!("a change was not noticed: {what}"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_are_the_same_as_before() {
        let theirs = others().aead_aes_256_gcm();
        let (header, iv, content) = ([0x80; 20], [1; NONCE], [9; 100]);
        let (mut a, mut b) = ([0; 116], [0; 116]);
        let mut cipher = theirs.create_cipher([7; 32], true);
        cipher.encrypt(&iv, &header, &content, &mut a).unwrap();
        let mut cipher = Packets.create_cipher([7; 32], true);
        cipher.encrypt(&iv, &header, &content, &mut b).unwrap();
        assert_eq!(a, b);

        let mut plain = [0; 100];
        let parts: [&[u8]; 2] = [&header[..5], &header[5..]];
        assert_eq!(cipher.decrypt(&iv, &parts, &a, &mut plain).unwrap(), 100);
        assert_eq!(plain, content);
        a[50] ^= 1;
        assert!(cipher.decrypt(&iv, &parts, &a, &mut plain).is_err());
        assert_eq!(plain, [0; 100]);
        assert!(cipher.decrypt(&iv, &parts, &a[..15], &mut plain).is_err());
    }

    #[test]
    fn the_comparison_notices_differences() {
        compare(|key| Some(software(key))).unwrap();

        struct Lazy;
        impl Gcm for Lazy {
            fn seal(&mut self, _: &[u8; 12], _: &[u8], _: &mut [u8]) -> Option<[u8; TAG]> {
                Some([0; TAG])
            }
            fn open(&mut self, _: &[u8; 12], _: &[u8], _: &mut [u8], _: &[u8; TAG]) -> bool {
                true
            }
        }
        assert!(compare(|_| Some(Box::new(Lazy))).is_err());
    }
}
