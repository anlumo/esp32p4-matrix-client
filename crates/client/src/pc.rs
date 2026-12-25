//! HTTP on the PC, for the simulator and the tests, and flash in a file.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use http::{Request, Response};
use p4m_core::kv::{Flash, SECTOR, StoreError};

use crate::api::Http;

struct Pc(ureq::Agent);

pub fn http() -> Arc<dyn Http> {
    let config = ureq::Agent::config_builder().http_status_as_error(false);
    Arc::new(Pc(config.build().into()))
}

impl Http for Pc {
    fn send(
        &self,
        request: Request<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Response<Vec<u8>>, String> {
        let (parts, body) = request.into_parts();
        let answer = if body.is_empty() {
            let request = self.0.configure_request(Request::from_parts(parts, ()));
            self.0.run(request.timeout_global(Some(timeout)).build())
        } else {
            let request = self.0.configure_request(Request::from_parts(parts, body));
            self.0.run(request.timeout_global(Some(timeout)).build())
        };
        let (parts, mut body) = answer.map_err(|e| e.to_string())?.into_parts();
        let body = body.read_to_vec().map_err(|e| e.to_string())?;
        Ok(Response::from_parts(parts, body))
    }
}

/// Bytes that a flash chip programs in one go.
const PAGE: usize = 256;
/// About what the chip on the board needs: 8 MB are erased in a minute.
const ERASE_TIME: Duration = Duration::from_millis(30);
const WRITE_TIME: Duration = Duration::from_micros(400);

/// Flash in a file. It changes page by page, in order and as slowly as the real
/// one, so that `kill -9` leaves behind what a power cut would.
pub struct FileFlash {
    file: File,
    size: usize,
}

fn failed(e: std::io::Error) -> StoreError {
    StoreError(e.to_string())
}

impl FileFlash {
    /// A new file gets this size, an existing one keeps its own.
    pub fn open(path: &Path, size: usize) -> Result<Self, StoreError> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        let file = options.open(path).map_err(failed)?;
        let mut len = file.metadata().map_err(failed)?.len() as usize;
        if len == 0 {
            file.write_all_at(&vec![0xFF; size], 0).map_err(failed)?;
            len = size;
        }
        Ok(Self { file, size: len })
    }
}

impl Flash for FileFlash {
    fn size(&self) -> usize {
        self.size
    }

    fn read(&self, offset: usize, to: &mut [u8]) -> Result<(), StoreError> {
        self.file.read_exact_at(to, offset as u64).map_err(failed)
    }

    fn write(&mut self, mut offset: usize, mut data: &[u8]) -> Result<(), StoreError> {
        while !data.is_empty() {
            let len = data.len().min(PAGE - offset % PAGE);
            let (now, rest) = data.split_at(len);
            let mut old = vec![0; len];
            self.read(offset, &mut old)?;
            let fits = old.iter().zip(now).all(|(old, new)| old & new == *new);
            assert!(fits, "written without erasing at {offset}");
            std::thread::sleep(WRITE_TIME);
            self.file.write_all_at(now, offset as u64).map_err(failed)?;
            offset += len;
            data = rest;
        }
        Ok(())
    }

    fn erase(&mut self, offset: usize, len: usize) -> Result<(), StoreError> {
        for sector in (offset..offset + len).step_by(SECTOR) {
            std::thread::sleep(ERASE_TIME);
            let erased = self.file.write_all_at(&[0xFF; SECTOR], sector as u64);
            erased.map_err(failed)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use p4m_core::kv::{Batch, Kv};

    use super::*;

    #[test]
    fn a_store_in_a_file_can_be_opened_again() {
        let path = std::env::temp_dir().join(format!("p4m-flash-{}", std::process::id()));
        let open = || Kv::open(Box::new(FileFlash::open(&path, 16 * SECTOR).unwrap())).unwrap();
        // More than one half holds.
        for i in 0..12_u8 {
            let mut batch = Batch::default();
            batch.put("a", vec![i; 5000]);
            open().write(batch).unwrap();
        }
        assert_eq!(open().get("a").unwrap(), [11; 5000]);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 16 * 4096);
        std::fs::remove_file(&path).unwrap();
    }
}
