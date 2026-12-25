//! AES-GCM in the chip's hardware, which so far only TLS uses. Only measured, see
//! `crypto` in src/remote/calls.rs.

use std::ffi::c_int;

use esp_idf_svc::sys::EspError;
use esp_idf_svc::sys::{ESP_FAIL, esp};

/// `esp_gcm_context` is smaller. It is not in the bindings.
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
}

const AES: c_int = 2;
const ENCRYPT: c_int = 1;
pub const TAG: usize = 16;

pub struct Gcm(Box<Context>);

fn check(rc: c_int) -> Result<(), EspError> {
    esp!(if rc == 0 { 0 } else { ESP_FAIL })
}

impl Gcm {
    pub fn new(key: &[u8]) -> Result<Self, EspError> {
        let mut new = Self(Box::new([0; 80]));
        unsafe {
            esp_aes_gcm_init(&mut *new.0);
            check(esp_aes_gcm_setkey(
                &mut *new.0,
                AES,
                key.as_ptr(),
                key.len() as u32 * 8,
            ))?;
        }
        Ok(new)
    }

    /// `output`: as long as the input, and then the tag.
    pub fn encrypt(
        &mut self,
        iv: &[u8; 12],
        header: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), EspError> {
        let (output, tag) = output.split_at_mut(input.len());
        assert!(tag.len() == TAG);
        check(unsafe {
            esp_aes_gcm_crypt_and_tag(
                &mut *self.0,
                ENCRYPT,
                input.len(),
                iv.as_ptr(),
                iv.len(),
                header.as_ptr(),
                header.len(),
                input.as_ptr(),
                output.as_mut_ptr(),
                TAG,
                tag.as_mut_ptr(),
            )
        })
    }
}

impl Drop for Gcm {
    fn drop(&mut self) {
        unsafe { esp_aes_gcm_free(&mut *self.0) };
    }
}
