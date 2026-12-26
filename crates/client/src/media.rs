//! Loading the pictures of chats.

use std::cell::Cell;
use std::io::Read;
use std::time::Instant;

use log::info;
use matrix_sdk_crypto::AttachmentDecryptor;
use p4m_core::picture::{self, Breath, JpegUnit, Pixels};
use ruma::api::client::authenticated_media::{get_content, get_content_thumbnail};
use ruma::events::room::EncryptedFile;
use ruma::media::Method;
use ruma::{MxcUri, UInt};

use crate::api::Error;
use crate::client::Client;
use crate::room::{File, Image};

/// Photos of phones mostly have 2 to 5 MB.
const MAX_FILE: usize = 6 << 20;
/// During a call, which needs the memory and the time for itself.
const MAX_IN_CALL: usize = 2 << 20;

/// Why there is no picture.
#[derive(Debug)]
pub enum PictureError {
    /// The file or the picture in it.
    TooLarge,
    /// Not a kind we can read.
    Format,
    /// Damaged, or not what the sender encrypted.
    Broken,
    /// It can work later.
    Request(Error),
}

impl std::fmt::Display for PictureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => f.write_str("the picture is too large"),
            Self::Format => f.write_str("unknown format"),
            Self::Broken => f.write_str("the picture is damaged"),
            Self::Request(e) => e.fmt(f),
        }
    }
}

impl From<picture::Error> for PictureError {
    fn from(e: picture::Error) -> Self {
        match e {
            picture::Error::Format => Self::Format,
            picture::Error::TooLarge => Self::TooLarge,
            picture::Error::Broken => Self::Broken,
        }
    }
}

type Result<T> = std::result::Result<T, PictureError>;

/// Where a picture can come from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Source<'a> {
    File(&'a File),
    /// The server makes it smaller, which also turns other formats into JPEG or PNG.
    FromServer(&'a File),
}

/// What to try, the best first.
fn sources(image: &Image, whole_first: bool) -> Vec<Source<'_>> {
    let whole = Source::File(&image.file);
    let small = if image.file.secret.is_none() {
        Some(Source::FromServer(&image.file))
    } else {
        image.thumbnail.as_ref().map(Source::File)
    };
    let mut sources: Vec<_> = small.into_iter().chain([whole]).collect();
    if whole_first {
        sources.reverse();
    }
    sources
}

impl Client {
    /// Load a picture and make it fit into this size. `large` is for looking at it, the
    /// other one for the conversation. Takes seconds. `in_call`: a smaller version has to
    /// be enough, if there is one.
    pub fn load_picture(
        &self,
        image: &Image,
        large: bool,
        in_call: bool,
        max: (u32, u32),
        unit: Option<&dyn JpegUnit>,
    ) -> Result<Pixels> {
        let mut failure = None;
        for source in sources(image, large && !in_call) {
            let start = Instant::now();
            let loaded = self.load(source, max, if in_call { MAX_IN_CALL } else { MAX_FILE });
            let loading = start.elapsed();
            let result = loaded.and_then(|data| {
                let start = Instant::now();
                let pixels = picture::decode(&data, max, unit)?;
                info!(
                    "picture {pixels:?}: {} KB in {} ms, decoded in {} ms",
                    data.len() / 1024,
                    loading.as_millis(),
                    start.elapsed().as_millis()
                );
                Ok(pixels)
            });
            match result {
                Ok(pixels) => return Ok(pixels),
                // What is wrong with the picture itself says more than that the server
                // could not make it smaller.
                Err(e) if matches!(source, Source::File(f) if *f == image.file) => {
                    info!(
                        "whole picture, after {} ms: {e}",
                        start.elapsed().as_millis()
                    );
                    failure = Some(e);
                }
                Err(e) => {
                    info!("smaller picture: {e}");
                    failure.get_or_insert(e);
                }
            }
        }
        Err(failure.unwrap_or(PictureError::Broken))
    }

    fn load(&self, source: Source, max: (u32, u32), most: usize) -> Result<Vec<u8>> {
        let (Source::File(file) | Source::FromServer(file)) = source;
        let url = <&MxcUri>::from(&*file.url);
        let (server, id) = url.parts().map_err(|_| PictureError::Broken)?;
        let (server, id) = (server.to_owned(), id.to_owned());
        let data = if let Source::FromServer(_) = source {
            let (width, height) = (UInt::from(max.0), UInt::from(max.1));
            let mut request = get_content_thumbnail::v1::Request::new(id, server, width, height);
            request.method = Some(Method::Scale);
            self.api.download(request)
        } else {
            // Saves loading it. A sender who lies is stopped by the limit below and that
            // of the HTTP client.
            if file.size.is_some_and(|size| size > most as u64) {
                return Err(PictureError::TooLarge);
            }
            self.api.download(get_content::v1::Request::new(id, server))
        };
        let data = data.map_err(PictureError::Request)?;
        if data.len() > most {
            return Err(PictureError::TooLarge);
        }
        match &file.secret {
            Some(secret) => decrypt(data, secret),
            None => Ok(data),
        }
    }
}

/// What is still encrypted, in a buffer that is overwritten from its beginning.
struct Rest<'a> {
    data: &'a [Cell<u8>],
    at: usize,
}

impl Read for Rest<'_> {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        let from = &self.data[self.at..];
        let count = from.len().min(to.len());
        for (to, from) in to.iter_mut().zip(from) {
            *to = from.get();
        }
        self.at += count;
        Ok(count)
    }
}

/// Fails if the file is not the one that was encrypted. A photo is there only once: the
/// memory of the board has no place for a second one.
fn decrypt(mut data: Vec<u8>, secret: &serde_json::Value) -> Result<Vec<u8>> {
    let secret: EncryptedFile =
        serde_json::from_value(secret.clone()).map_err(|_| PictureError::Broken)?;
    let cells = Cell::from_mut(&mut data[..]).as_slice_of_cells();
    let mut rest = Rest { data: cells, at: 0 };
    let decryptor = AttachmentDecryptor::new(&mut rest, secret.into());
    let mut decryptor = decryptor.map_err(|_| PictureError::Broken)?;
    let mut part = vec![0; 16 * 1024];
    let mut done = 0;
    let mut breath = Breath::default();
    loop {
        breath.take();
        // The last time, this compares the checksum.
        let count = decryptor.read(&mut part);
        let count = count.map_err(|_| PictureError::Broken)?;
        if count == 0 {
            break;
        }
        // As long as what was read, so never ahead of it.
        for (to, from) in cells[done..].iter().zip(&part[..count]) {
            to.set(*from);
        }
        done += count;
    }
    data.truncate(done);
    Ok(data)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use matrix_sdk_crypto::AttachmentEncryptor;

    use super::*;

    fn file(url: &str, encrypted: bool) -> File {
        File {
            url: url.into(),
            secret: encrypted.then(Default::default),
            size: None,
        }
    }

    #[test]
    fn small_ones_come_from_the_server_or_the_sender() {
        let mut image = Image {
            name: "a".into(),
            caption: None,
            size: None,
            file: file("whole", false),
            thumbnail: Some(file("small", false)),
        };
        let from_server = Source::FromServer(&image.file);
        let whole = Source::File(&image.file);
        assert_eq!(sources(&image, false), [from_server, whole]);
        assert_eq!(sources(&image, true), [whole, from_server]);

        // The server cannot read these.
        image.file = file("whole", true);
        let small = image.thumbnail.clone().unwrap();
        let whole = Source::File(&image.file);
        assert_eq!(sources(&image, false), [Source::File(&small), whole]);
        image.thumbnail = None;
        assert_eq!(sources(&image, false), [Source::File(&image.file)]);
    }

    #[test]
    fn a_changed_file_is_refused() {
        let content = vec![7; 100_000];
        let mut plain = Cursor::new(content.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut plain);
        let mut encrypted = Vec::new();
        encryptor.read_to_end(&mut encrypted).unwrap();
        let mut secret = serde_json::to_value(encryptor.finish()).unwrap();
        secret["url"] = "mxc://a/b".into();
        assert_eq!(decrypt(encrypted.clone(), &secret).unwrap(), content);
        encrypted[50_000] ^= 1;
        let changed = decrypt(encrypted, &secret);
        assert!(matches!(changed, Err(PictureError::Broken)));
        let nonsense = decrypt(vec![1; 10], &"x".into());
        assert!(matches!(nonsense, Err(PictureError::Broken)));
    }
}
