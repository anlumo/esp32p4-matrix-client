//! One of the two WebRTC connections to the server.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use log::{debug, warn};
use serde_json::Value;
use str0m::bwe::Bitrate;
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::config::{CryptoProvider, DtlsCert};
use str0m::format::CodecConfig;
use str0m::media::{KeyframeRequestKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig, RtcError};

use crate::session::{self, Side};

/// Packets that are kept to send them again. The default is for a lot more memory.
const KEEP_AUDIO: usize = 10;
const KEEP_VIDEO: usize = 200;
/// Baseline 3.1 with and without the constraints, as all browsers know it.
const H264_CONSTRAINED: u32 = 0x42e01f;
const H264_BASELINE: u32 = 0x42001f;

/// How much gets through to the server, before we know anything about it.
const FIRST_GUESS: Bitrate = Bitrate::kbps(300);

/// Below this nobody speaks.
const QUIET: i8 = -60;

/// A connection may be away for this long before we do something about it.
const PATIENCE: Duration = Duration::from_secs(3);
/// If that did not help until then, or if it never worked, begin anew.
const GIVE_UP: Duration = Duration::from_secs(15);

pub(crate) struct Peer {
    pub rtc: Rtc,
    side: Side,
    local: SocketAddr,
    /// When str0m wants to be called, and when it was called for that.
    timeout: Instant,
    called: Option<Instant>,
    /// Candidates that arrived before the description they belong to.
    early: Option<Vec<Candidate>>,
    /// Since when it should work, but does not.
    pub down: Option<Instant>,
    /// It worked, and nothing was tried since.
    pub was_up: bool,
}

fn codecs(side: Side, codecs: &mut CodecConfig) {
    codecs.clear();
    // Without redundancy: the server would have to take it apart, and cannot do that
    // when the content is encrypted.
    codecs.enable_opus(true, false);
    codecs.add_h264(108.into(), Some(109.into()), true, H264_CONSTRAINED);
    if side == Side::Receive {
        codecs.enable_vp8(true);
        codecs.add_h264(127.into(), Some(121.into()), true, H264_BASELINE);
    }
}

impl Peer {
    pub fn new(
        side: Side,
        crypto: Arc<CryptoProvider>,
        cert: DtlsCert,
        local: SocketAddr,
        now: Instant,
    ) -> Result<Self, RtcError> {
        let mut config = RtcConfig::new()
            .set_crypto_provider(crypto)
            .set_dtls_cert(cert)
            .set_send_buffer_audio(KEEP_AUDIO)
            .set_send_buffer_video(KEEP_VIDEO)
            // Whoever plays the sound has a buffer of its own.
            .set_reordering_size_audio(2)
            .set_reordering_timeout_audio(Some(Duration::from_millis(60)));
        if side == Side::Send {
            config = config.enable_bwe(Some(FIRST_GUESS));
        }
        codecs(side, config.codec_config());
        let mut rtc = config.build(now);
        rtc.add_local_candidate(Candidate::host(local, "udp")?);
        Ok(Self {
            rtc,
            side,
            local,
            timeout: now,
            called: None,
            early: Some(Vec::new()),
            down: None,
            was_up: false,
        })
    }

    pub fn timeout(&self) -> Instant {
        self.timeout
    }

    /// Until when it has to work again.
    pub fn deadline(&self) -> Option<Instant> {
        let patience = if self.was_up { PATIENCE } else { GIVE_UP };
        self.down.map(|d| d + patience)
    }

    /// The device has another address now. Needs an ICE restart.
    pub fn move_to(&mut self, local: SocketAddr) -> Result<(), RtcError> {
        if local != self.local {
            let last = Candidate::host(self.local, "udp")?;
            self.rtc.direct_api().invalidate_candidate(&last);
            self.rtc.add_local_candidate(Candidate::host(local, "udp")?);
            self.local = local;
        }
        Ok(())
    }

    /// Returns the answer.
    pub fn accept_offer(&mut self, sdp: &str, now: Instant) -> Result<String, RtcError> {
        let offer = SdpOffer::from_sdp_string(sdp)?;
        let answer = self.rtc.sdp_api().accept_offer(offer)?;
        self.described(now);
        Ok(answer.to_sdp_string())
    }

    pub fn accept_answer(
        &mut self,
        pending: str0m::change::SdpPendingOffer,
        sdp: &str,
        now: Instant,
    ) -> Result<(), RtcError> {
        let answer = SdpAnswer::from_sdp_string(sdp)?;
        self.rtc.sdp_api().accept_answer(pending, answer)?;
        self.described(now);
        Ok(())
    }

    fn described(&mut self, now: Instant) {
        for candidate in self.early.take().into_iter().flatten() {
            self.rtc.add_remote_candidate(candidate);
        }
        if !self.rtc.is_connected() {
            self.down.get_or_insert(now);
        }
    }

    /// A candidate as browsers write it.
    pub fn add_candidate(&mut self, json: &str) {
        let json: Value = serde_json::from_str(json).unwrap_or_default();
        let text = json["candidate"].as_str().unwrap_or("");
        // The server can be reached over TCP as well, but we have only UDP.
        if text
            .split(' ')
            .nth(2)
            .is_none_or(|p| !p.eq_ignore_ascii_case("udp"))
        {
            return;
        }
        match Candidate::from_sdp_string(text) {
            Ok(candidate) => match &mut self.early {
                Some(early) => early.push(candidate),
                None => self.rtc.add_remote_candidate(candidate),
            },
            Err(e) => warn!("unreadable candidate: {e}"),
        }
    }

    pub fn receive(&mut self, from: SocketAddr, data: &[u8], now: Instant) -> Result<(), RtcError> {
        let Ok(contents) = data.try_into() else {
            debug!("not a packet of WebRTC");
            return Ok(());
        };
        let packet = Receive {
            proto: Protocol::Udp,
            source: from,
            destination: self.local,
            contents,
        };
        let input = Input::Receive(now, packet);
        // Anybody can send to our address.
        if self.rtc.accepts(&input) {
            self.rtc.handle_input(input)?;
        }
        Ok(())
    }

    /// Send a frame. There is only one codec for each kind of media.
    pub fn write(
        &mut self,
        mid: Mid,
        data: Vec<u8>,
        time: MediaTime,
        level: Option<i8>,
        now: Instant,
    ) -> Result<(), RtcError> {
        let Some(mut writer) = self.rtc.writer(mid) else {
            return Ok(());
        };
        let Some(number) = writer.payload_params().next().map(|p| p.pt()) else {
            warn!("the server does not want our codec");
            return Ok(());
        };
        if let Some(level) = level {
            writer = writer.audio_level(level, level > QUIET);
        }
        writer.write(number, now, time, data)?;
        // It becomes packets when the time is handled, even if that was done just now.
        self.called = None;
        Ok(())
    }

    /// Find out whether this much gets through.
    pub fn look_for_bandwidth(&mut self, bits_per_second: u64) {
        let wanted = Bitrate::bps(bits_per_second);
        self.rtc.bwe().set_bitrate(Bitrate::ZERO, wanted);
    }

    pub fn want_key_frame(&mut self, mid: Mid) {
        if let Some(mut writer) = self.rtc.writer(mid)
            && let Err(e) = writer.request_keyframe(None, KeyframeRequestKind::Pli)
        {
            debug!("no key frame: {e}");
        }
    }

    /// Returns whether there was something to do. At one point in time only once, as
    /// str0m may want to be called again right away.
    pub fn on_time(&mut self, now: Instant) -> Result<bool, RtcError> {
        if self.timeout > now || self.called == Some(now) {
            return Ok(false);
        }
        self.called = Some(now);
        self.rtc.handle_input(Input::Timeout(now))?;
        Ok(true)
    }

    /// Has to be called after every change. Returns what is not about the connection.
    pub fn drain(
        &mut self,
        out: &mut VecDeque<session::Output>,
        now: Instant,
    ) -> Result<Vec<Event>, RtcError> {
        let mut events = Vec::new();
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(at) => {
                    self.timeout = at;
                    return Ok(events);
                }
                Output::Transmit(packet) => out.push_back(session::Output::Datagram {
                    side: self.side,
                    to: packet.destination,
                    data: packet.contents.into(),
                }),
                Output::Event(Event::Connected) => {
                    debug!("{:?}: connected", self.side);
                    self.down = None;
                    self.was_up = true;
                }
                Output::Event(Event::IceConnectionStateChange(state)) => {
                    debug!("{:?}: {state:?}", self.side);
                    if state == IceConnectionState::Disconnected {
                        self.down.get_or_insert(now);
                    } else if self.rtc.is_connected() {
                        self.down = None;
                        self.was_up = true;
                    }
                }
                Output::Event(event) => events.push(event),
            }
        }
    }
}

/// Which track the server sends in which section of its offer.
pub(crate) fn tracks_by_mid(sdp: &str) -> Vec<(Mid, String)> {
    let mut found = Vec::new();
    for section in sdp.split("\nm=").skip(1) {
        let line = |name: &str| section.lines().find_map(|l| l.strip_prefix(name));
        // One that is over keeps its place, but nothing comes any more.
        if line("a=inactive").is_some() {
            continue;
        }
        let (mid, track) = (line("a=mid:"), line("a=msid:"));
        if let (Some(mid), Some(track)) = (mid, track.and_then(|t| t.split(' ').nth(1))) {
            found.push((Mid::from(mid.trim()), track.trim().to_string()));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_in_an_offer() {
        let sdp = "v=0\r\ns=-\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\n\
                   m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=sendonly\r\na=msid:PA_x|s TR_a\r\n\
                   m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:2\r\na=inactive\r\na=msid:PA_x|s TR_b\r\n";
        assert_eq!(tracks_by_mid(sdp), [(Mid::from("1"), "TR_a".to_string())]);
    }
}
