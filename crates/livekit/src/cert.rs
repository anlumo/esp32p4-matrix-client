//! Our certificate for the encryption between us and the server (DTLS). Made here,
//! because the usual way brings aws-lc, which does not build for the ESP32-P4.
//!
//! The other side only compares its hash with the one that the websocket announced, so
//! the rest of the content does not matter.

use p256::ecdsa::signature::Signer;
use p256::ecdsa::{DerSignature, SigningKey};
use p256::pkcs8::{EncodePrivateKey, EncodePublicKey};
use str0m::config::DtlsCert;

/// ecdsa-with-SHA256
const ALGORITHM: &[u8] = &[
    0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
];
/// The common name.
const NAME_TYPE: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];

const INTEGER: u8 = 0x02;
const BITS: u8 = 0x03;
const TEXT: u8 = 0x0c;
const TIME: u8 = 0x17;
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const VERSION: u8 = 0xa0;

/// One DER value made of these parts.
fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length: usize = parts.iter().map(|p| p.len()).sum();
    let mut value = vec![tag];
    match length {
        0..0x80 => value.push(length as u8),
        0x80..0x100 => value.extend([0x81, length as u8]),
        _ => value.extend([0x82, (length >> 8) as u8, length as u8]),
    }
    parts.iter().for_each(|p| value.extend_from_slice(p));
    value
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("no random numbers");
    bytes
}

pub(crate) fn certificate() -> DtlsCert {
    let key = loop {
        // Almost every number is a key.
        if let Ok(key) = SigningKey::from_slice(&random::<32>()) {
            break key;
        }
    };
    let mut serial: [u8; 16] = random();
    // Positive and without a zero in front.
    serial[0] = serial[0] & 0x7f | 0x40;
    let name = der(SEQUENCE, &[NAME_TYPE, &der(TEXT, &[b"p4m"])]);
    let name = der(SEQUENCE, &[&der(SET, &[&name])]);
    // The clock of the display may not be set yet.
    let times = [
        der(TIME, &[b"200101000000Z"]),
        der(TIME, &[b"491231235959Z"]),
    ];
    let public = key.verifying_key().to_public_key_der().expect("a key");
    let content = der(
        SEQUENCE,
        &[
            &der(VERSION, &[&der(INTEGER, &[&[2]])]),
            &der(INTEGER, &[&serial]),
            ALGORITHM,
            &name,
            &der(SEQUENCE, &[&times[0], &times[1]]),
            &name,
            public.as_bytes(),
        ],
    );
    let signature: DerSignature = key.sign(&content);
    let signature = der(BITS, &[&[0], signature.as_bytes()]);
    DtlsCert {
        certificate: der(SEQUENCE, &[&content, ALGORITHM, &signature]),
        private_key: key.to_pkcs8_der().expect("a key").as_bytes().to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths() {
        assert_eq!(der(4, &[&[1], &[2, 3]]), [4, 3, 1, 2, 3]);
        assert_eq!(der(4, &[&[0; 200]])[..3], [4, 0x81, 200]);
        assert_eq!(der(4, &[&[0; 300]])[..4], [4, 0x82, 1, 44]);
    }

    #[test]
    fn every_certificate_is_another_one() {
        let (a, b) = (certificate(), certificate());
        assert!(a.certificate != b.certificate && a.private_key != b.private_key);
        // The whole of it is one value.
        let length = usize::from(a.certificate[2]) << 8 | usize::from(a.certificate[3]);
        assert_eq!(a.certificate.len(), length + 4);
    }
}
