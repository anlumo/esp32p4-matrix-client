//! Loads the pictures of chats, one at a time, in a task that is only there while there
//! is something to do: its stack is large.

use std::sync::{Arc, Mutex};

use log::warn;
use p4m_client::client::Client;
use p4m_client::media::PictureError;
use p4m_client::room::Image;
use p4m_core::picture::{Pixels, reserve};
use p4m_ui::slint::SharedPixelBuffer;
use p4m_ui::slint::platform::software_renderer::Rgb565Pixel;

use crate::calls::Calls;
use crate::matrix::{Host, Update};

/// In the conversation. One of the sizes that servers have ready.
pub const SMALL: (u32, u32) = (320, 240);
/// As large as the screen, without the place of the status icons.
pub const LARGE: (u32, u32) = (1200, 720);

/// Shared with the screens, so handing it over costs no time there.
#[derive(Clone)]
pub struct Picture(pub SharedPixelBuffer<Rgb565Pixel>);

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}x{})", self.0.width(), self.0.height())
    }
}

impl TryFrom<Pixels> for Picture {
    type Error = PictureError;

    fn try_from(pixels: Pixels) -> Result<Self, PictureError> {
        // Slint would end the program without enough memory.
        drop(reserve::<u16>(pixels.rgb565.len() + 64)?);
        let mut buffer = SharedPixelBuffer::new(pixels.width, pixels.height);
        let to = buffer.make_mut_slice().iter_mut();
        for (to, from) in to.zip(&pixels.rgb565) {
            *to = Rgb565Pixel(*from);
        }
        Ok(Self(buffer))
    }
}

struct Job {
    client: Arc<Client>,
    key: String,
    image: Image,
    large: bool,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    /// The task is there.
    running: bool,
}

pub(crate) struct Loader {
    host: Arc<dyn Host>,
    calls: Arc<Calls>,
    queue: Mutex<Queue>,
}

impl Loader {
    pub fn new(host: Arc<dyn Host>, calls: Arc<Calls>) -> Arc<Self> {
        Arc::new(Self {
            host,
            calls,
            queue: Default::default(),
        })
    }

    pub fn load(self: &Arc<Self>, client: Arc<Client>, key: String, image: Image, large: bool) {
        let mut queue = self.queue.lock().unwrap();
        queue.jobs.push(Job {
            client,
            key,
            image,
            large,
        });
        if !std::mem::replace(&mut queue.running, true) {
            drop(queue);
            let to = self.clone();
            self.host.spawn("pictures", Box::new(move || to.run()));
        }
    }

    /// Forget what waits.
    pub fn clear(&self) {
        self.queue.lock().unwrap().jobs.clear();
    }

    /// The last one first: the user looks at it now.
    fn next(&self) -> Option<Job> {
        let mut queue = self.queue.lock().unwrap();
        let job = queue.jobs.pop();
        queue.running = job.is_some();
        job
    }

    fn run(&self) {
        let unit = self.host.jpeg_unit();
        while let Some(job) = self.next() {
            let max = if job.large { LARGE } else { SMALL };
            let picture = job
                .client
                .load_picture(
                    &job.image,
                    job.large,
                    self.calls.view().is_some(),
                    max,
                    unit.as_deref(),
                )
                .and_then(Picture::try_from);
            if let Err(e) = &picture {
                warn!("picture: {e}");
            }
            self.host.report(Update::Picture {
                key: job.key,
                large: job.large,
                picture: picture.map_err(Arc::new),
            });
        }
    }
}
