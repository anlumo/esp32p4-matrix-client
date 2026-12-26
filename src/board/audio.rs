//! Loudspeaker (ES8311) and microphones (ES7210), both on one I2S port. The order
//! and the values of the registers are those of Espressif's `esp_codec_dev`.

use p4m_core::channel::{RecvTimeoutError, channel};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::sys::*;
use log::{error, info};
use p4m_core::volume;
use p4m_sound::{Ear, STEP, VOICE_STEP};

use super::{I2cDevice, check};
use crate::tasks::{SOUND, Task};

/// Samples per second in both directions, always left and right in turns.
pub use p4m_sound::RATE;

const SPEAKER_ADDRESS: u16 = 0x18;
const MICROPHONES_ADDRESS: u16 = 0x40;
const AMPLIFIER: gpio_num_t = gpio_num_t_GPIO_NUM_53;
/// What fits into the DMA buffers: 8 of 5 ms.
const BUFFERS: u32 = 8;
const BUFFER_FRAMES: u32 = RATE / 200;
const TIMEOUT_MS: u32 = 1000;
/// Of these, a call keeps so much filled for the loudspeaker. With 2 steps there was a gap
/// every few minutes while the whole screen changed.
const AHEAD: usize = 3 * STEP;
/// Opus and the echo canceller put a lot there when they are set up. It is in the PSRAM,
/// where they were as fast as with stack and data in the internal memory.
const CALL_STACK: usize = 256 * 1024;
/// Milliseconds from [`Audio::converse`] through the loudspeaker to the microphones and
/// back, for the echo canceller. Measured: 34 to 37.
pub const ECHO_DELAY: i32 = 30;

struct Chip(I2cDevice);

impl Chip {
    fn set(&self, register: u8, value: u8) -> Result<(), EspError> {
        self.0.write(&[register, value])
    }

    fn set_all(&self, values: &[(u8, u8)]) -> Result<(), EspError> {
        values.iter().try_for_each(|&(r, v)| self.set(r, v))
    }

    fn change(&self, register: u8, mask: u8, value: u8) -> Result<(), EspError> {
        let mut old = [0];
        self.0.write_read(&[register], &mut old)?;
        self.set(register, old[0] & !mask | value & mask)
    }
}

struct Channel(i2s_chan_handle_t);
// SAFETY: the driver locks the channel for every call.
unsafe impl Send for Channel {}
unsafe impl Sync for Channel {}

pub struct Audio {
    output: Channel,
    input: Channel,
    speaker: Mutex<Chip>,
    microphones: Mutex<Chip>,
    speaker_percent: AtomicU32,
    microphone_percent: AtomicU32,
    muted: AtomicBool,
    /// Whoever plays something holds this: a call, ringing or a short tone.
    playing: Mutex<()>,
}

static AUDIO: OnceLock<Audio> = OnceLock::new();

/// Buffers of 5 ms that came too late for the loudspeaker, and that nobody took from the
/// microphones. The first one also counts while nothing is played.
static GAPS_OUT: AtomicU32 = AtomicU32::new(0);
static GAPS_IN: AtomicU32 = AtomicU32::new(0);

pub fn gaps() -> (u32, u32) {
    (
        GAPS_OUT.load(Ordering::Relaxed),
        GAPS_IN.load(Ordering::Relaxed),
    )
}

unsafe extern "C" fn count_gap(
    _: i2s_chan_handle_t,
    _: *mut i2s_event_data_t,
    count: *mut core::ffi::c_void,
) -> bool {
    // SAFETY: one of the two statics above.
    unsafe { &*count.cast::<AtomicU32>() }.fetch_add(1, Ordering::Relaxed);
    false
}

/// `None` if the chips did not answer at the start.
pub fn audio() -> Option<&'static Audio> {
    AUDIO.get()
}

/// Set up both chips with the stored volumes. The amplifier stays off and nothing is
/// recorded until somebody wants it.
pub fn start(speaker: u32, microphone: u32) -> Result<(), EspError> {
    // The chips need the clock before they are set up.
    let (output, input) = open_i2s()?;
    let audio = Audio {
        output,
        input,
        speaker: Mutex::new(Chip(I2cDevice::new(SPEAKER_ADDRESS)?)),
        microphones: Mutex::new(Chip(I2cDevice::new(MICROPHONES_ADDRESS)?)),
        speaker_percent: Default::default(),
        microphone_percent: Default::default(),
        muted: AtomicBool::new(false),
        playing: Mutex::new(()),
    };
    check(unsafe { gpio_reset_pin(AMPLIFIER) }, "amplifier pin")?;
    check(
        unsafe { gpio_set_direction(AMPLIFIER, gpio_mode_t_GPIO_MODE_OUTPUT) },
        "amplifier pin",
    )?;
    audio.amplifier(false);
    set_up_speaker(&audio.speaker.lock().unwrap())?;
    set_up_microphones(&audio.microphones.lock().unwrap())?;
    audio.set_speaker(speaker);
    audio.set_microphone(microphone);
    info!("audio is ready, speaker {speaker} %, microphone {microphone} %");
    let _ = AUDIO.set(audio);
    Ok(())
}

fn open_i2s() -> Result<(Channel, Channel), EspError> {
    let (mut output, mut input) = (core::ptr::null_mut(), core::ptr::null_mut());
    unsafe {
        let mut port: i2s_chan_config_t = core::mem::zeroed();
        port.id = 1;
        port.role = i2s_role_t_I2S_ROLE_MASTER;
        port.dma_desc_num = BUFFERS;
        port.dma_frame_num = BUFFER_FRAMES;
        // Silence, not the last sound again, when nobody writes.
        port.__bindgen_anon_1.auto_clear = true;
        check(i2s_new_channel(&port, &mut output, &mut input), "I2S port")?;

        let mut config: i2s_std_config_t = core::mem::zeroed();
        config.clk_cfg.sample_rate_hz = RATE;
        config.clk_cfg.clk_src = soc_periph_i2s_clk_src_t_I2S_CLK_SRC_DEFAULT;
        config.clk_cfg.mclk_multiple = i2s_mclk_multiple_t_I2S_MCLK_MULTIPLE_256;
        let slot = &mut config.slot_cfg;
        slot.data_bit_width = i2s_data_bit_width_t_I2S_DATA_BIT_WIDTH_16BIT;
        slot.slot_bit_width = i2s_slot_bit_width_t_I2S_SLOT_BIT_WIDTH_AUTO;
        slot.slot_mode = i2s_slot_mode_t_I2S_SLOT_MODE_STEREO;
        slot.slot_mask = i2s_std_slot_mask_t_I2S_STD_SLOT_BOTH;
        slot.ws_width = 16;
        slot.bit_shift = true;
        slot.left_align = true;
        config.gpio_cfg.mclk = gpio_num_t_GPIO_NUM_13;
        config.gpio_cfg.bclk = gpio_num_t_GPIO_NUM_12;
        config.gpio_cfg.ws = gpio_num_t_GPIO_NUM_10;
        config.gpio_cfg.dout = gpio_num_t_GPIO_NUM_9;
        config.gpio_cfg.din = gpio_num_t_GPIO_NUM_11;
        check(i2s_channel_init_std_mode(output, &config), "I2S output")?;
        check(i2s_channel_init_std_mode(input, &config), "I2S input")?;
        let mut events: i2s_event_callbacks_t = core::mem::zeroed();
        events.on_send_q_ovf = Some(count_gap);
        let count = (&raw const GAPS_OUT).cast_mut().cast();
        check(
            i2s_channel_register_event_callback(output, &events, count),
            "I2S output",
        )?;
        let mut events: i2s_event_callbacks_t = core::mem::zeroed();
        events.on_recv_q_ovf = Some(count_gap);
        let count = (&raw const GAPS_IN).cast_mut().cast();
        check(
            i2s_channel_register_event_callback(input, &events, count),
            "I2S input",
        )?;
        // The output makes the clock for both directions, so it always runs.
        check(i2s_channel_enable(output), "I2S output")?;
    }
    Ok((Channel(output), Channel(input)))
}

fn set_up_speaker(chip: &Chip) -> Result<(), EspError> {
    // The first transfer to this chip can get lost.
    let _ = chip.set(0x44, 0x08);
    chip.set_all(&[
        (0x44, 0x08),
        (0x0D, 0xFA),
        (0x01, 0x30),
        (0x02, 0x00),
        (0x03, 0x10),
        (0x16, 0x24),
        (0x04, 0x10),
        (0x05, 0x00),
        (0x0B, 0x00),
        (0x0C, 0x00),
        (0x10, 0x1F),
        (0x11, 0x7F),
        // The clocks come from us.
        (0x00, 0x80),
        (0x01, 0x3F),
        (0x13, 0x10),
        (0x1B, 0x0A),
        (0x1C, 0x6A),
    ])?;
    // 16 bits in I2S format, 48 kHz from a clock of 256 times that.
    chip.change(0x09, 0x5F, 0x0C)?;
    chip.change(0x0A, 0x5F, 0x0C)?;
    chip.change(0x02, 0xF8, 0x00)?;
    chip.change(0x03, 0x7F, 0x10)?;
    chip.change(0x04, 0x7F, 0x10)?;
    chip.change(0x07, 0x3F, 0x00)?;
    chip.set(0x08, 0xFF)?;
    chip.change(0x06, 0x3F, 0x03)?;
    // Power on.
    chip.set_all(&[
        (0x17, 0xBF),
        (0x0E, 0x02),
        (0x12, 0x00),
        (0x14, 0x1A),
        (0x0D, 0x01),
        (0x15, 0x40),
        (0x37, 0x08),
        (0x45, 0x00),
    ])?;
    // Not muted.
    chip.change(0x31, 0x60, 0x00)
}

fn set_up_microphones(chip: &Chip) -> Result<(), EspError> {
    chip.set_all(&[
        (0x00, 0xFF),
        (0x00, 0x41),
        (0x01, 0x3F),
        (0x09, 0x30),
        (0x0A, 0x30),
        // Filter against a constant offset.
        (0x23, 0x2A),
        (0x22, 0x0A),
        (0x20, 0x0A),
        (0x21, 0x2A),
    ])?;
    chip.change(0x08, 0x01, 0x00)?;
    chip.set_all(&[
        (0x40, 0x43),
        (0x41, 0x70),
        (0x42, 0x70),
        (0x07, 0x20),
        (0x02, 0xC1),
    ])?;
    // 16 bits in I2S format.
    chip.change(0x11, 0xE3, 0x60)?;
    chip.set_all(&[
        (0x06, 0x00),
        (0x40, 0x43),
        (0x47, 0x08),
        (0x48, 0x08),
        (0x49, 0x08),
        (0x4A, 0x08),
    ])?;
    // Inputs 1 and 2 are connected, 3 and 4 stay off.
    for gain in 0x43..=0x46 {
        chip.change(gain, 0x10, 0x00)?;
    }
    chip.set_all(&[(0x4B, 0xFF), (0x4C, 0xFF)])?;
    chip.change(0x01, 0x0B, 0x00)?;
    chip.set(0x4B, 0x00)?;
    chip.change(0x43, 0x10, 0x10)?;
    chip.change(0x44, 0x10, 0x10)?;
    chip.set_all(&[(0x12, 0x00), (0x40, 0x43), (0x00, 0x71), (0x00, 0x41)])
}

fn suspend_speaker(chip: &Chip) -> Result<(), EspError> {
    chip.set_all(&[
        (0x32, 0x00),
        (0x17, 0x00),
        (0x0E, 0xFF),
        (0x12, 0x02),
        (0x14, 0x00),
        (0x0D, 0xFA),
        (0x15, 0x00),
        (0x02, 0x10),
        (0x00, 0x00),
        (0x00, 0x1F),
        (0x01, 0x30),
        (0x01, 0x00),
        (0x45, 0x00),
        (0x0D, 0xFC),
        (0x02, 0x00),
    ])
}

fn suspend_microphones(chip: &Chip) -> Result<(), EspError> {
    chip.set_all(&[
        (0x47, 0xFF),
        (0x48, 0xFF),
        (0x49, 0xFF),
        (0x4A, 0xFF),
        (0x4B, 0xFF),
        (0x4C, 0xFF),
        (0x40, 0xC0),
        (0x01, 0x7F),
        (0x06, 0x07),
    ])
}

/// Both chips and their clock are off as long as this exists. Whoever wants to play
/// something waits.
pub struct Silence {
    audio: &'static Audio,
    _playing: MutexGuard<'static, ()>,
}

impl Silence {
    /// Waits for the end of what is played. `None` without audio.
    pub fn begin() -> Option<Self> {
        let audio = audio()?;
        let playing = audio.playing.lock().unwrap();
        // Errors are in the log. At the end everything is set up again.
        let _ = suspend_speaker(&audio.speaker.lock().unwrap())
            .and(suspend_microphones(&audio.microphones.lock().unwrap()))
            .inspect_err(|e| error!("audio off: {e}"));
        let _ = check(
            unsafe { i2s_channel_disable(audio.output.0) },
            "I2S output off",
        );
        Some(Self {
            audio,
            _playing: playing,
        })
    }
}

impl Drop for Silence {
    fn drop(&mut self) {
        let audio = self.audio;
        // The chips need the clock before they are set up.
        let _ = check(unsafe { i2s_channel_enable(audio.output.0) }, "I2S output");
        let _ = set_up_speaker(&audio.speaker.lock().unwrap())
            .and(set_up_microphones(&audio.microphones.lock().unwrap()))
            .inspect_err(|e| error!("audio on: {e}"));
        audio.set_speaker(audio.speaker_percent.load(Ordering::Relaxed));
        audio.set_microphone(audio.microphone_percent.load(Ordering::Relaxed));
    }
}

impl Audio {
    pub fn set_speaker(&self, percent: u32) {
        self.speaker_percent.store(percent, Ordering::Relaxed);
        let chip = self.speaker.lock().unwrap();
        if let Err(e) = chip.set(0x32, volume::speaker_register(percent)) {
            error!("volume of the speaker: {e}");
        }
    }

    pub fn set_microphone(&self, percent: u32) {
        self.microphone_percent.store(percent, Ordering::Relaxed);
        let gain = volume::microphone_gain(percent);
        self.muted.store(gain.is_none(), Ordering::Relaxed);
        let chip = self.microphones.lock().unwrap();
        for register in [0x43, 0x44] {
            if let Err(e) = chip.change(register, 0x0F, gain.unwrap_or(0)) {
                error!("volume of the microphone: {e}");
            }
        }
    }

    /// Off when nothing is played, because it hisses a little.
    pub fn amplifier(&self, on: bool) {
        unsafe { gpio_set_level(AMPLIFIER, on.into()) };
    }

    /// Start or stop recording.
    pub fn listen(&self, on: bool) -> Result<(), EspError> {
        let rc = unsafe {
            if on {
                i2s_channel_enable(self.input.0)
            } else {
                i2s_channel_disable(self.input.0)
            }
        };
        check(rc, "recording")
    }

    /// Play samples; waits while the buffers are full.
    pub fn play(&self, samples: &[i16]) -> Result<(), EspError> {
        EspError::convert(unsafe {
            i2s_channel_write(
                self.output.0,
                samples.as_ptr().cast(),
                size_of_val(samples),
                core::ptr::null_mut(),
                TIMEOUT_MS,
            )
        })
    }

    /// Wait until all that was played has left the buffers.
    pub fn drain(&self) {
        std::thread::sleep(Duration::from_millis(
            (BUFFERS * BUFFER_FRAMES * 1000 / RATE + 10).into(),
        ));
    }

    /// Play what `next` gives in steps of 10 ms, until it returns `false`.
    pub fn play_while(
        &self,
        mut next: impl FnMut(&mut [i16; STEP]) -> bool,
    ) -> Result<(), EspError> {
        let _playing = self.playing.lock().unwrap();
        self.amplifier(true);
        let mut run = || {
            loop {
                let mut out = [0; STEP];
                if !next(&mut out) {
                    return Ok(());
                }
                self.play(out.map(|sample| [sample; 2]).as_flattened())?;
            }
        };
        let result = run();
        self.drain();
        self.amplifier(false);
        result
    }

    /// Fill `samples` from the microphones; [`Self::listen`] first.
    pub fn record(&self, samples: &mut [i16]) -> Result<(), EspError> {
        EspError::convert(unsafe {
            i2s_channel_read(
                self.input.0,
                samples.as_mut_ptr().cast(),
                size_of_val(samples),
                core::ptr::null_mut(),
                TIMEOUT_MS,
            )
        })?;
        if self.muted.load(Ordering::Relaxed) {
            samples.fill(0);
        }
        Ok(())
    }
}

impl Audio {
    /// Both directions at once, in steps of 10 ms: `step` gets what both microphones
    /// heard and says what to play next, until it returns `false`. It has 10 ms for that
    /// on average, and about 15 ms once in a while. Run it with [`spawn_call`].
    ///
    /// Both directions have the same clock. So a sound always needs the same time from
    /// here to the microphones, which the echo canceller relies on.
    pub fn converse(
        &self,
        mut step: impl FnMut(&[[i16; 2]; STEP], &mut [i16; STEP]) -> bool,
    ) -> Result<(), EspError> {
        let mut heard = [[0; 2]; STEP];
        let mut both = [[0; 2]; STEP];
        let _playing = self.playing.lock().unwrap();
        self.listen(true)?;
        self.amplifier(true);
        let mut run = || {
            self.play(&[0; 2 * AHEAD])?;
            loop {
                self.record(heard.as_flattened_mut())?;
                let mut out = [0; STEP];
                if !step(&heard, &mut out) {
                    return Ok(());
                }
                for (to, sample) in both.iter_mut().zip(out) {
                    *to = [sample; 2];
                }
                self.play(both.as_flattened())?;
            }
        };
        let result = run();
        self.drain();
        self.amplifier(false);
        self.listen(false).and(result)
    }

    /// The sound of a call, until `listen` returns `false`: `listen` gives the next 10 ms
    /// for the loudspeaker, `talk` gets the next 10 ms of our voice. Start it in a task
    /// from [`spawn_call`].
    ///
    /// Both run on the other core, where they are more important than drawing: while the
    /// screen changes a lot, one core cannot do everything in time. That costs another
    /// 10 ms of delay. The result is how often `listen` was too late.
    pub fn call(
        &self,
        ear: &mut Ear,
        mut listen: impl FnMut(&mut [i16; STEP]) -> bool + Send,
        mut talk: impl FnMut(&[i16; VOICE_STEP]) + Send,
    ) -> Result<u32, EspError> {
        let (to_loudspeaker, sounds) = channel();
        let (to_talk, voices) = channel::<[i16; VOICE_STEP]>();
        let _ = to_loudspeaker.send([0; STEP]);
        let work = move || {
            for voice in voices {
                let mut sound = [0; STEP];
                if !listen(&mut sound) || to_loudspeaker.send(sound).is_err() {
                    break;
                }
                talk(&voice);
            }
        };
        let mut late = 0;
        std::thread::scope(|scope| {
            // Gone at the end, also after an error, and then the other task ends too.
            let to_talk = to_talk;
            let task = call_task("opus", Core::Core0);
            if let Err(e) = task.with(|builder| builder.spawn_scoped(scope, work)) {
                error!("no task for a call: {e}");
                return Err(EspError::from_infallible::<ESP_ERR_NO_MEM>());
            }
            self.converse(|heard, play| {
                match sounds.recv_timeout(Duration::from_millis(10)) {
                    Ok(sound) => *play = sound,
                    Err(RecvTimeoutError::Timeout) => late += 1,
                    Err(RecvTimeoutError::Disconnected) => return false,
                }
                // What was late makes the delay longer, so leave something out.
                if let Some(newest) = sounds.try_iter().last() {
                    *play = newest;
                }
                // The first microphone is enough, both hear the same.
                let voice = ear.step(&heard.map(|both| both[0]), play);
                to_talk.send(voice).is_ok()
            })
        })?;
        Ok(late)
    }
}

fn call_task(name: &str, core: Core) -> Task<'_> {
    Task {
        name,
        stack: CALL_STACK,
        priority: SOUND,
        core: Some(core),
    }
}

/// Start the task for [`Audio::call`], on the core that does not draw.
pub fn spawn_call<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    call_task("sound", Core::Core1).spawn(work)
}

/// A sine with soft ends, on both sides; `loudness` 1.0 is the most there is.
pub fn tone(hz: u32, milliseconds: u32, loudness: f32) -> Vec<i16> {
    let frames = RATE * milliseconds / 1000;
    let soft = (RATE / 100) as f32;
    let sample = |i: u32| {
        let turn = (i * hz % RATE) as f32 / RATE as f32;
        let end = (i.min(frames - 1 - i) as f32 / soft).min(1.0);
        ((turn * std::f32::consts::TAU).sin() * end * loudness * 32767.0) as i16
    };
    (0..frames).flat_map(|i| [sample(i); 2]).collect()
}

/// A short tone, to hear how loud the speaker is now. During a call the call shows that.
pub fn chime() {
    let Some(audio) = audio() else { return };
    let play = move || {
        let Ok(_playing) = audio.playing.try_lock() else {
            return;
        };
        audio.amplifier(true);
        std::thread::sleep(Duration::from_millis(20));
        if let Err(e) = audio.play(&tone(660, 180, 0.3)) {
            error!("playing a tone: {e}");
        }
        audio.drain();
        audio.amplifier(false);
    };
    let thread = std::thread::Builder::new().name("chime".into());
    if let Err(e) = thread.stack_size(8192).spawn(play) {
        error!("no thread for a tone: {e}");
    }
}
