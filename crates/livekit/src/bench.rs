//! How long the encryption of a call takes, for measurements on the board.

use std::fmt::Write;
use std::time::Instant;

use crate::crypt::{Codec, Decryptor, Encryptor};

const ROUNDS: u32 = 500;

/// Microseconds for each packet of `bytes`: between the callers and on the way to the
/// server, in both directions.
pub fn encryption(bytes: usize) -> String {
    let mut text = format!("{bytes} bytes, us per packet:");
    let mut time = |what: &str, work: &mut dyn FnMut()| {
        let start = Instant::now();
        (0..ROUNDS).for_each(|_| work());
        let each = start.elapsed().as_secs_f32() * 1e6 / ROUNDS as f32;
        let _ = write!(text, " {what} {each:.0}");
    };
    let frame = vec![0x5a; bytes];
    let (mut encryptor, mut decryptor) = (Encryptor::new(), Decryptor::default());
    encryptor.set_key(0, &[7; 32]);
    decryptor.set_key("a", 0, &[7; 32]);
    let sealed = encryptor.encrypt(Codec::Opus, &frame).unwrap();
    time("frame-encrypt", &mut || {
        encryptor.encrypt(Codec::Opus, &frame).unwrap();
    });
    time("frame-decrypt", &mut || {
        decryptor.decrypt("a", Codec::Opus, &sealed).unwrap();
    });

    // What is in a packet after the encryption between the callers.
    let srtp = str0m_rust_crypto::default_provider().srtp_provider;
    let (header, iv) = ([0x80; 20], [1; 12]);
    let mut packet = vec![0; sealed.len() + 16];
    let mut plain = vec![0; sealed.len()];
    // LiveKit and str0m agree on the one with 256 bits.
    let mut gcm = srtp.aead_aes_256_gcm().create_cipher([7; 32], true);
    gcm.encrypt(&iv, &header, &sealed, &mut packet).unwrap();
    let arrived = packet.clone();
    time("srtp-256-encrypt", &mut || {
        gcm.encrypt(&iv, &header, &sealed, &mut packet).unwrap();
    });
    time("srtp-256-decrypt", &mut || {
        gcm.decrypt(&iv, &[&header], &arrived, &mut plain).unwrap();
    });
    let mut gcm = srtp.aead_aes_128_gcm().create_cipher([7; 16], true);
    time("srtp-128-encrypt", &mut || {
        gcm.encrypt(&iv, &header, &sealed, &mut packet).unwrap();
    });
    text
}

/// What the software makes of such a packet, to compare the hardware with: header, IV,
/// content and result, with a key of 32 times 7.
pub fn sealed(bytes: usize) -> ([u8; 20], [u8; 12], Vec<u8>, Vec<u8>) {
    let content: Vec<u8> = (0..bytes).map(|i| (i * 7) as u8).collect();
    let (header, iv) = ([0x80; 20], [1; 12]);
    let mut packet = vec![0; bytes + 16];
    let srtp = str0m_rust_crypto::default_provider().srtp_provider;
    let mut gcm = srtp.aead_aes_256_gcm().create_cipher([7; 32], true);
    gcm.encrypt(&iv, &header, &content, &mut packet).unwrap();
    (header, iv, content, packet)
}

#[cfg(test)]
mod tests {
    #[test]
    fn it_runs() {
        assert!(super::encryption(80).contains("srtp-256-decrypt"));
    }
}
