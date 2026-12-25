//! AES-GCM in the chip's hardware, for calls. It takes less than half of the time that the
//! software needs, already for packets of 80 bytes. TLS uses it too, and ESP-IDF takes
//! care of that.

use std::ffi::c_int;

use log::error;
use p4m_livekit::aes::{Gcm, NONCE, TAG, software};

/// `esp_gcm_context` is smaller, about 400 bytes. It is not in the bindings.
type Context = [u64; 80];

unsafe extern "C" {
    fn esp_aes_gcm_init(context: *mut Context);
    fn esp_aes_gcm_free(context: *mut Context);
    fn esp_aes_gcm_setkey(context: *mut Context, cipher: c_int, key: *const u8, bits: u32)
    -> c_int;
    fn esp_aes_gcm_crypt_and_tag(
        context: *mut Context,
        mode: c_int,
        length: usize,
        iv: *const u8,
        iv_length: usize,
        header: *const u8,
        header_length: usize,
        input: *const u8,
        output: *mut u8,
        tag_length: usize,
        tag: *mut u8,
    ) -> c_int;
    fn esp_aes_gcm_auth_decrypt(
        context: *mut Context,
        length: usize,
        iv: *const u8,
        iv_length: usize,
        header: *const u8,
        header_length: usize,
        tag: *const u8,
        tag_length: usize,
        input: *const u8,
        output: *mut u8,
    ) -> c_int;
}

const AES: c_int = 2;
const ENCRYPT: c_int = 1;

struct Hardware {
    context: Box<Context>,
    /// The hardware wants something to do.
    empty: Box<dyn Gcm>,
}

pub fn hardware(key: &[u8]) -> Option<Box<dyn Gcm>> {
    let mut new = Hardware {
        context: Box::new([0; 80]),
        empty: software(key),
    };
    let rc = unsafe {
        esp_aes_gcm_init(&mut *new.context);
        esp_aes_gcm_setkey(&mut *new.context, AES, key.as_ptr(), key.len() as u32 * 8)
    };
    if rc != 0 {
        error!("no AES in hardware: {rc}");
        return None;
    }
    Some(Box::new(new))
}

impl Gcm for Hardware {
    fn seal(&mut self, nonce: &[u8; NONCE], header: &[u8], data: &mut [u8]) -> Option<[u8; TAG]> {
        if data.is_empty() {
            return self.empty.seal(nonce, header, data);
        }
        let mut tag = [0; TAG];
        let place = data.as_mut_ptr();
        // SAFETY: input and output may be the same.
        let rc = unsafe {
            esp_aes_gcm_crypt_and_tag(
                &mut *self.context,
                ENCRYPT,
                data.len(),
                nonce.as_ptr(),
                NONCE,
                header.as_ptr(),
                header.len(),
                place,
                place,
                TAG,
                tag.as_mut_ptr(),
            )
        };
        if rc != 0 {
            error!("AES: {rc}");
        }
        (rc == 0).then_some(tag)
    }

    fn open(
        &mut self,
        nonce: &[u8; NONCE],
        header: &[u8],
        data: &mut [u8],
        tag: &[u8; TAG],
    ) -> bool {
        if data.is_empty() {
            return self.empty.open(nonce, header, data, tag);
        }
        let place = data.as_mut_ptr();
        // SAFETY: input and output may be the same.
        let rc = unsafe {
            esp_aes_gcm_auth_decrypt(
                &mut *self.context,
                data.len(),
                nonce.as_ptr(),
                NONCE,
                header.as_ptr(),
                header.len(),
                tag.as_ptr(),
                TAG,
                place,
                place,
            )
        };
        rc == 0
    }
}

impl Drop for Hardware {
    fn drop(&mut self) {
        unsafe { esp_aes_gcm_free(&mut *self.context) };
    }
}
