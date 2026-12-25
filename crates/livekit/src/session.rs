//! Our stay in a LiveKit room: puts the conversation with the server and the two WebRTC
//! connections together (`RTCEngine.ts` in client-sdk-js).

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use str0m::RtcError;
use str0m::bwe::BweKind;
use str0m::change::SdpPendingOffer;
use str0m::config::{CryptoProvider, DtlsCert};
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid};

use crate::cert::certificate;
use crate::crypt::{Codec, Decryptor, Encryptor};
use crate::h264;
use crate::peer::{Peer, tracks_by_mid};
use crate::proto::{
    AddTrack, Encryption, Join, Mute, Participant, Quality, Request, Response, SessionDescription,
    SimulcastCodec, State, SyncState, Target, TrackInfo, TrackPublished, TrackSource, TrackType,
    UpdateSubscription, UpdateTrackSettings, VideoLayer,
};
use crate::signal::{End, News, Signal, Step};

/// The connection to send with or the one to receive with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Send,
    Receive,
}

/// As much as our video may need, see [`Event::Bandwidth`].
const BANDWIDTH: u64 = 800_000;
/// So often we ask for a picture that stands for itself while others come instead.
const ASK_EVERY: Duration = Duration::from_millis(500);

const SIDES: [Side; 2] = [Side::Send, Side::Receive];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Audio,
    Video,
}

/// What somebody else sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    /// Its name on the server.
    pub id: String,
    /// Who sends it, see `p4m_rtc::member::Member::identities`.
    pub identity: String,
    pub kind: Kind,
    /// Not the camera or the microphone but what is on a screen.
    pub screen: bool,
    pub muted: bool,
    /// The largest size of a video.
    pub size: (u32, u32),
    /// Of a video, if the server says it and we know it.
    pub codec: Option<Codec>,
}

/// A piece of what somebody sends, decrypted: a packet of sound or a picture.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    /// The track.
    pub id: String,
    pub codec: Codec,
    pub data: Vec<u8>,
    /// When it is to be played, on the sender's clock: 48000 (sound) or 90000 (video) are
    /// one second. Begins anywhere.
    pub time: u64,
    /// Of the last RTP packet of it. The next frame begins with the number after that.
    pub sequence: u16,
    /// Something is missing before this one.
    pub gap: bool,
    /// A picture that stands for itself.
    pub key: bool,
}

impl std::fmt::Debug for Frame {
    /// Without the content, which is nobody's business.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let Self {
            id, codec, time, ..
        } = self;
        write!(
            f,
            "Frame({id}, {codec:?}, {} bytes, {time})",
            self.data.len()
        )
    }
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// We are in the room, for the first time or again.
    Connected,
    /// The connection is lost and tried again.
    Interrupted,
    /// What we send gets through now, or no longer. That can be so for some seconds
    /// without the websocket.
    Media(bool),
    /// There is a track, or something about it has changed.
    Track(Track),
    Gone {
        id: String,
    },
    Frame(Frame),
    /// Somebody needs a picture that stands for itself in the video that we send.
    KeyFrameWanted,
    /// So many bits per second get through to the server, for all that we send. Only
    /// while we send a video.
    Bandwidth(u32),
    /// Somebody else begins to speak or stops.
    Speaks {
        identity: String,
        on: bool,
    },
    /// It is over.
    Ended(End),
}

/// What the caller has to do.
#[derive(PartialEq)]
pub enum Output {
    /// Open a websocket with the header `Authorization: Bearer <token>`. If `fresh`,
    /// also two new UDP sockets, otherwise keep them. Then call [`Session::opened`] or
    /// [`Session::closed`].
    Connect {
        url: String,
        /// A secret.
        token: String,
        fresh: bool,
    },
    /// A binary message for the websocket.
    Message(Vec<u8>),
    /// Close the websocket. No need to call [`Session::closed`].
    Close,
    /// Send this from the socket of that side.
    Datagram {
        side: Side,
        to: SocketAddr,
        data: Vec<u8>,
    },
    Event(Event),
}

/// A track of somebody else.
struct Remote {
    track: Track,
    encrypted: bool,
    participant: String,
    mid: Option<Mid>,
    /// The index of the key of the last frame.
    key: Option<u8>,
    /// The last frame was lost or could not be decrypted.
    gap: bool,
    unreadable: bool,
}

/// A track of our own.
struct Local {
    kind: Kind,
    /// Our name for it.
    cid: String,
    size: (u32, u32),
    muted: bool,
    /// The server's answer.
    info: Option<TrackInfo>,
    /// Where it is in the connection, once that is negotiated.
    mid: Option<Mid>,
}

/// An offer that waits for its answer.
struct Offer {
    id: u32,
    pending: SdpPendingOffer,
    /// The tracks that are new in it.
    new: Vec<(Kind, Mid)>,
}

pub struct Session {
    signal: Signal,
    crypto: Arc<CryptoProvider>,
    cert: DtlsCert,
    /// Whether everybody encrypts what they send.
    encrypted: bool,
    encryptor: Encryptor,
    decryptor: Decryptor,
    /// How frames end that the server has made up, for example silence.
    injected: Vec<u8>,
    /// Ours on the server.
    sid: String,
    /// Our address for each side.
    local: Option<[SocketAddr; 2]>,
    /// For sending and for receiving.
    peers: Option<[Peer; 2]>,
    /// The last [`Event::Media`].
    up: bool,
    offer: Option<Offer>,
    offers: u32,
    /// Something has changed since the last offer.
    offer_again: bool,
    /// The server's last offer and our answer to it.
    received: Option<[SessionDescription; 2]>,
    locals: Vec<Local>,
    /// Our video can only go on with a picture that stands for itself, and when we asked
    /// for it.
    incoherent: bool,
    asked: Option<Instant>,
    remotes: Vec<Remote>,
    /// The videos that the caller wants to see.
    watched: HashSet<String>,
    /// The videos that need a picture that stands for itself.
    incomplete: HashSet<String>,
    out: VecDeque<Output>,
}

impl Session {
    /// The address and the token are from `p4m_rtc::transport::access`. `encrypted` as
    /// the Matrix room is.
    pub fn new(server: &str, token: &str, encrypted: bool, now: Instant) -> Self {
        Self {
            signal: Signal::new(server, token, now),
            crypto: Arc::new(str0m_rust_crypto::default_provider()),
            cert: certificate(),
            encrypted,
            encryptor: Encryptor::new(),
            decryptor: Decryptor::default(),
            injected: Vec::new(),
            sid: String::new(),
            local: None,
            peers: None,
            up: false,
            offer: None,
            offers: 0,
            offer_again: false,
            received: None,
            locals: Vec::new(),
            incoherent: true,
            asked: None,
            remotes: Vec::new(),
            watched: HashSet::new(),
            incomplete: HashSet::new(),
            out: VecDeque::new(),
        }
    }

    /// The websocket is open. `local` are the addresses of the UDP sockets for sending
    /// and receiving, with the IP address that this device has now.
    pub fn opened(&mut self, local: [SocketAddr; 2], now: Instant) {
        self.local = Some(local);
        self.signal.opened(now);
    }

    /// The websocket is closed or could not be opened. `refused`: the server answered
    /// with a status of 4xx.
    pub fn closed(&mut self, refused: bool, now: Instant) {
        self.signal.closed(refused, now);
    }

    /// A binary message from the websocket.
    pub fn message(&mut self, message: &[u8], now: Instant) {
        self.signal.message(message, now);
    }

    /// A packet from the UDP socket of that side.
    pub fn datagram(&mut self, side: Side, from: SocketAddr, data: &[u8], now: Instant) {
        self.with_peer(side, now, |peer| peer.receive(from, data, now));
    }

    /// Call it after everything else until it returns `None`, and again when
    /// [`Session::timeout`] is over.
    pub fn poll(&mut self, now: Instant) -> Option<Output> {
        loop {
            if let Some(output) = self.out.pop_front() {
                return Some(output);
            }
            let up = self.is_up(Side::Send);
            if up != self.up {
                self.up = up;
                self.event(Event::Media(up));
            } else if let Some(step) = self.signal.step(now) {
                self.step(step, now);
            } else if !self.on_time(now) {
                return None;
            }
        }
    }

    pub fn timeout(&self) -> Option<Instant> {
        let ready = self.signal.is_ready();
        let peers = self.peers.iter().flatten();
        let peers = peers.flat_map(|p| [Some(p.timeout()), p.deadline().filter(|_| ready)]);
        peers.flatten().chain(self.signal.timeout()).min()
    }

    fn on_time(&mut self, now: Instant) -> bool {
        self.ask_for_key_frames(now);
        let mut busy = false;
        for side in SIDES {
            self.with_peer(side, now, |peer| {
                busy |= peer.on_time(now)?;
                Ok(())
            });
        }
        if self.signal.is_ready() {
            self.watch_over(now);
        }
        busy
    }

    /// Notices when the media does not get through although the websocket works.
    fn watch_over(&mut self, now: Instant) {
        let Some(peers) = &mut self.peers else {
            return;
        };
        let mut late = peers.iter_mut();
        let Some(peer) = late.find(|p| p.deadline().is_some_and(|d| now >= d)) else {
            return;
        };
        // First gently, and if that does not help from the beginning.
        let resume = std::mem::take(&mut peer.was_up);
        warn!("no connection for the media, continue: {resume}");
        self.signal.reconnect(resume, now);
    }

    /// Do something with a connection and take what comes out of it. If that fails, get
    /// a new one.
    fn with_peer<T>(
        &mut self,
        side: Side,
        now: Instant,
        act: impl FnOnce(&mut Peer) -> Result<T, RtcError>,
    ) -> Option<T> {
        let peer = &mut self.peers.as_mut()?[side as usize];
        let done = act(peer);
        let events = peer.drain(&mut self.out, now);
        match (done, events) {
            (Ok(done), Ok(events)) => {
                for event in events {
                    self.media(event);
                }
                Some(done)
            }
            (Err(e), _) | (_, Err(e)) => {
                warn!("{side:?}: {e}");
                self.peers = None;
                self.signal.reconnect(false, now);
                None
            }
        }
    }

    fn media(&mut self, event: str0m::Event) {
        let data = match event {
            str0m::Event::MediaData(data) => data,
            str0m::Event::KeyframeRequest(_) => return self.event(Event::KeyFrameWanted),
            str0m::Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => {
                let bits = estimate.as_u64().try_into().unwrap_or(u32::MAX);
                return self.event(Event::Bandwidth(bits));
            }
            _ => return,
        };
        let codec = match data.params.spec().codec {
            str0m::format::Codec::Opus => Codec::Opus,
            str0m::format::Codec::Vp8 => Codec::Vp8,
            str0m::format::Codec::H264 => Codec::H264,
            _ => return,
        };
        let here = |r: &&mut Remote| r.mid == Some(data.mid);
        let Some(remote) = self.remotes.iter_mut().find(here) else {
            return;
        };
        remote.gap |= !data.contiguous;
        if !self.injected.is_empty() && data.data.ends_with(&self.injected) {
            return;
        }
        let id = &remote.track.id;
        let content = if self.encrypted != remote.encrypted {
            Err("not encrypted like the room".to_string())
        } else if self.encrypted {
            let identity = &remote.track.identity;
            let content = self.decryptor.decrypt(identity, codec, &data.data);
            content.map_err(|e| format!("{e:?}"))
        } else {
            Ok(data.data.to_vec())
        };
        match content {
            Ok(content) => {
                if std::mem::take(&mut remote.unreadable) {
                    info!("{id} can be decrypted");
                }
                let key = data.data.last().copied().filter(|_| self.encrypted);
                if remote.key != key {
                    info!("{id} uses key {key:?}");
                    remote.key = key;
                }
                let frame = Frame {
                    id: id.clone(),
                    codec,
                    data: content,
                    time: data.time.numer(),
                    sequence: data.seq_range.end().as_u16(),
                    gap: std::mem::take(&mut remote.gap),
                    key: data.is_keyframe(),
                };
                self.event(Event::Frame(frame));
            }
            Err(e) => {
                remote.gap = true;
                // There can be 50 in a second.
                if !std::mem::replace(&mut remote.unreadable, true) {
                    warn!("{id} cannot be decrypted: {e}");
                }
            }
        }
    }

    /// Encrypt with this from now on. Only when `p4m_rtc::keys` says so.
    pub fn set_own_key(&mut self, index: u8, key: &[u8]) {
        self.encryptor.set_key(index, key);
    }

    /// The key of somebody else, for each of their identities.
    pub fn set_key(&mut self, identity: &str, index: u8, key: &[u8]) {
        self.decryptor.set_key(identity, index, key);
        // A video that waited for the key goes on with the next whole picture.
        let waits = |r: &&Remote| {
            r.unreadable && r.track.kind == Kind::Video && r.track.identity == identity
        };
        let waiting = self.remotes.iter().filter(waits);
        self.incomplete.extend(waiting.map(|r| r.track.id.clone()));
    }

    /// Ask for a picture that stands for itself, after a gap or for a new decoder. Not
    /// for every frame: it is large, and the sender makes it for everybody.
    pub fn want_key_frame(&mut self, id: &str) {
        self.incomplete.insert(id.into());
    }

    fn ask_for_key_frames(&mut self, now: Instant) {
        for id in std::mem::take(&mut self.incomplete) {
            let mut remotes = self.remotes.iter();
            let remote = remotes.find(|r| r.track.kind == Kind::Video && r.track.id == id);
            if let Some(mid) = remote.and_then(|r| r.mid) {
                self.with_peer(Side::Receive, now, |peer| {
                    peer.want_key_frame(mid);
                    Ok(())
                });
            }
        }
    }

    /// Send a picture, as H.264 with 00 00 01 or 00 00 00 01 before each unit. The first
    /// one and those after [`Event::KeyFrameWanted`] have to stand for themselves and
    /// bring their settings (SPS and PPS). Otherwise like `send_sound`. After one that was
    /// dropped, so are all others until one stands for itself.
    pub fn send_picture(&mut self, frame: &[u8], time: Duration, now: Instant) {
        if !self.can_send(Kind::Video) {
            self.incoherent = true;
            return;
        }
        if self.incoherent && !h264::is_key(frame) {
            if self.asked.is_none_or(|at| now - at >= ASK_EVERY) {
                self.asked = Some(now);
                self.event(Event::KeyFrameWanted);
            }
            return;
        }
        (self.incoherent, self.asked) = (false, None);
        let time = MediaTime::from_90khz(time.as_micros() as u64 * 9 / 100);
        self.send(Codec::H264, frame, time, None, now);
    }

    /// A picture is left out because there is no time for it.
    pub fn skip_picture(&mut self) {
        self.incoherent = true;
    }

    /// Send an Opus packet that begins at this time, counted from any point. `level`: how
    /// loud it is, from -127 for silence to 0, for showing who speaks. The server sees it.
    /// Dropped as long as there is no connection or no key.
    pub fn send_sound(&mut self, packet: &[u8], time: Duration, level: i8, now: Instant) {
        let time = MediaTime::new(
            time.as_micros() as u64 * 48 / 1000,
            Frequency::FORTY_EIGHT_KHZ,
        );
        self.send(Codec::Opus, packet, time, Some(level), now);
    }

    fn can_send(&self, kind: Kind) -> bool {
        let local = self.locals.iter().find(|l| l.kind == kind);
        let ready = local.is_some_and(|l| l.mid.is_some() && !l.muted);
        ready && self.is_up(Side::Send) && (!self.encrypted || self.encryptor.has_key())
    }

    fn send(
        &mut self,
        codec: Codec,
        data: &[u8],
        time: MediaTime,
        level: Option<i8>,
        now: Instant,
    ) {
        let kind = match codec {
            Codec::Opus => Kind::Audio,
            Codec::Vp8 | Codec::H264 => Kind::Video,
        };
        let local = self.locals.iter().find(|l| l.kind == kind && !l.muted);
        let Some(mid) = local.and_then(|l| l.mid) else {
            return;
        };
        if !self.is_up(Side::Send) {
            return;
        }
        let data = if self.encrypted {
            let Some(data) = self.encryptor.encrypt(codec, data) else {
                return;
            };
            data
        } else {
            data.to_vec()
        };
        self.with_peer(Side::Send, now, |peer| {
            peer.write(mid, data, time, level, now)
        });
    }

    fn event(&mut self, event: Event) {
        self.out.push_back(Output::Event(event));
    }

    fn step(&mut self, step: Step, now: Instant) {
        match step {
            Step::Connect { url, token, resume } => {
                let fresh = !resume;
                if fresh {
                    self.peers = None;
                }
                self.out.push_back(Output::Connect { url, token, fresh });
            }
            Step::Send(message) => self.out.push_back(Output::Message(message)),
            Step::Close => self.out.push_back(Output::Close),
            Step::News(News::Joined(join)) => self.joined(join, now),
            Step::News(News::Resumed) => self.resumed(now),
            Step::News(News::Lost) => self.event(Event::Interrupted),
            Step::News(News::Message(message)) => self.handle(message, now),
            Step::News(News::End(end)) => {
                self.peers = None;
                self.event(Event::Ended(end));
            }
        }
    }

    fn joined(&mut self, join: Join, now: Instant) {
        let me = join.participant.unwrap_or_default();
        info!("joined LiveKit as {}", me.identity);
        self.sid = me.sid;
        self.injected = join.injected_trailer;
        self.offer = None;
        self.offer_again = false;
        self.received = None;
        let Some(local) = self.local else {
            return;
        };
        let new = |side: Side| {
            let (crypto, cert) = (self.crypto.clone(), self.cert.clone());
            Peer::new(side, crypto, cert, local[side as usize], now)
        };
        match (new(Side::Send), new(Side::Receive)) {
            (Ok(send), Ok(receive)) => self.peers = Some([send, receive]),
            (Err(e), _) | (_, Err(e)) => {
                warn!("no WebRTC: {e}");
                self.signal.leave();
                return;
            }
        }
        for gone in std::mem::take(&mut self.remotes) {
            self.event(Event::Gone { id: gone.track.id });
        }
        self.incoherent = true;
        self.look_for_bandwidth();
        self.event(Event::Connected);
        for local in &mut self.locals {
            (local.info, local.mid) = (None, None);
            self.signal.send(add_track(local, self.encrypted));
        }
        for participant in join.others {
            self.participant(participant);
        }
    }

    fn resumed(&mut self, now: Instant) {
        // Nobody knows whether the server has seen the last offer.
        let (Some(peers), Some(local), None) = (&mut self.peers, self.local, &self.offer) else {
            self.signal.reconnect(false, now);
            return;
        };
        info!("back on LiveKit");
        let [offer, answer] = match self.received.clone() {
            Some([offer, answer]) => [Some(offer), Some(answer)],
            None => [None, None],
        };
        let published = self.locals.iter().filter_map(|l| {
            let track = Some(l.info.clone()?);
            Some(TrackPublished {
                cid: l.cid.clone(),
                track,
            })
        });
        let wanted = self.remotes.iter().filter(|r| wants(&self.watched, r));
        self.signal.send_first(Request::SyncState(SyncState {
            offer,
            answer,
            subscription: Some(UpdateSubscription {
                tracks: wanted.map(|r| r.track.id.clone()).collect(),
                subscribe: true,
            }),
            published: published.collect(),
        }));
        for (peer, local) in peers.iter_mut().zip(local) {
            if let Err(e) = peer.move_to(local) {
                warn!("no new address: {e}");
            }
            if peer.down.is_some() {
                peer.down = Some(now);
            }
        }
        self.event(Event::Connected);
        // The server does the same for the other side.
        if self.locals.iter().any(|l| l.mid.is_some()) {
            self.negotiate(true, now);
        }
    }

    fn handle(&mut self, message: Response, now: Instant) {
        match message {
            Response::Offer(offer) => self.offered(offer, now),
            Response::Answer(answer) => self.answered(&answer, now),
            Response::Trickle(trickle) => {
                let side = match trickle.target() {
                    Target::Publisher => Side::Send,
                    Target::Subscriber => Side::Receive,
                };
                self.with_peer(side, now, |peer| {
                    peer.add_candidate(&trickle.candidate);
                    Ok(())
                });
            }
            Response::Update(update) => {
                for participant in update.participants {
                    self.participant(participant);
                }
            }
            Response::TrackPublished(TrackPublished { cid, track }) => {
                if let Some(local) = self.locals.iter_mut().find(|l| l.cid == cid) {
                    // That can have changed since we asked.
                    if let Some(track) = &track
                        && track.muted != local.muted
                    {
                        let (sid, muted) = (track.sid.clone(), local.muted);
                        self.signal.send(Request::Mute(Mute { sid, muted }));
                    }
                    local.info = track;
                    self.negotiate(false, now);
                }
            }
            Response::Speakers(changed) => {
                for speaker in changed.speakers {
                    let mut remotes = self.remotes.iter();
                    if let Some(remote) = remotes.find(|r| r.participant == speaker.sid) {
                        let identity = remote.track.identity.clone();
                        let on = speaker.active;
                        self.event(Event::Speaks { identity, on });
                    }
                }
            }
            Response::Mute(mute) => info!("LiveKit mutes {}: {}", mute.sid, mute.muted),
            Response::TrackUnpublished(track) => warn!("LiveKit drops our track {}", track.sid),
            Response::Subscription(answer) if answer.error != 0 => {
                warn!("we do not get {}: {}", answer.track, answer.error);
            }
            Response::Answered(answer) if answer.reason != 0 => {
                warn!("LiveKit refuses: {} {}", answer.reason, answer.message);
            }
            _ => {}
        }
    }

    /// The server offers what it wants to send us.
    fn offered(&mut self, offer: SessionDescription, now: Instant) {
        let answer = |peer: &mut Peer| peer.accept_offer(&offer.sdp, now);
        let Some(sdp) = self.with_peer(Side::Receive, now, answer) else {
            return;
        };
        let tracks = tracks_by_mid(&offer.sdp);
        debug!("LiveKit offers {tracks:?}");
        for remote in &mut self.remotes {
            let place = tracks.iter().find(|(_, id)| *id == remote.track.id);
            remote.mid = place.map(|(mid, _)| *mid);
        }
        let answer = SessionDescription {
            kind: "answer".into(),
            sdp,
            id: offer.id,
        };
        self.received = Some([offer, answer.clone()]);
        self.signal.send(Request::Answer(answer));
    }

    /// Tell the server what we send, if that has changed. `restart`: also look for a new
    /// way for the packets.
    fn negotiate(&mut self, restart: bool, now: Instant) {
        if self.offer.is_some() {
            self.offer_again = true;
            return;
        }
        let ready = |l: &&Local| l.info.is_some() && l.mid.is_none();
        let new = self.locals.iter().filter(ready);
        let new: Vec<_> = new.map(|l| (l.kind, l.cid.clone())).collect();
        let offer = self.with_peer(Side::Send, now, |peer| {
            let mut changes = peer.rtc.sdp_api();
            let mids = new.into_iter().map(|(kind, cid)| {
                let media = match kind {
                    Kind::Audio => MediaKind::Audio,
                    Kind::Video => MediaKind::Video,
                };
                let stream = Some("p4m".into());
                let mid = changes.add_media(media, Direction::SendOnly, stream, Some(cid), None);
                (kind, mid)
            });
            let mids: Vec<_> = mids.collect();
            if restart {
                changes.ice_restart(true);
            }
            Ok(changes
                .apply()
                .map(|(offer, pending)| (offer, pending, mids)))
        });
        let Some(Some((offer, pending, new))) = offer else {
            return;
        };
        self.offers += 1;
        let id = self.offers;
        self.offer = Some(Offer { id, pending, new });
        self.signal.send(Request::Offer(SessionDescription {
            kind: "offer".into(),
            sdp: offer.to_sdp_string(),
            id,
        }));
    }

    fn answered(&mut self, answer: &SessionDescription, now: Instant) {
        // Older servers do not repeat the number.
        let ours = |o: &mut Offer| answer.id == 0 || answer.id == o.id;
        let Some(offer) = self.offer.take_if(ours) else {
            return;
        };
        let accept = |peer: &mut Peer| peer.accept_answer(offer.pending, &answer.sdp, now);
        if self.with_peer(Side::Send, now, accept).is_none() {
            return;
        }
        for (kind, mid) in offer.new {
            if let Some(local) = self.locals.iter_mut().find(|l| l.kind == kind) {
                local.mid = Some(mid);
            }
        }
        if std::mem::take(&mut self.offer_again) {
            self.negotiate(false, now);
        }
    }

    fn participant(&mut self, participant: Participant) {
        if participant.sid == self.sid {
            return;
        }
        let gone = participant.state() == State::Disconnected;
        let there = |id: &str| !gone && participant.tracks.iter().any(|t| t.sid == id);
        let same = |r: &Remote| r.participant == participant.sid;
        // Somebody can join again before the server has noticed that they were gone.
        let again = |r: &Remote| !gone && r.track.identity == participant.identity;
        let left = self.remotes.extract_if(.., |r| match same(r) {
            true => !there(&r.track.id),
            false => again(r),
        });
        let left: Vec<Remote> = left.collect();
        for remote in left {
            self.event(Event::Gone {
                id: remote.track.id,
            });
        }
        if gone {
            return;
        }
        for info in &participant.tracks {
            let Some(track) = read_track(info, &participant.identity) else {
                continue;
            };
            let encrypted = info.encryption() != Encryption::None;
            if let Some(known) = self.remotes.iter_mut().find(|r| r.track.id == track.id) {
                known.encrypted = encrypted;
                if known.track != track {
                    known.track = track.clone();
                    self.event(Event::Track(track));
                }
                continue;
            }
            let remote = Remote {
                track: track.clone(),
                encrypted,
                participant: participant.sid.clone(),
                mid: None,
                key: None,
                gap: false,
                unreadable: false,
            };
            self.event(Event::Track(track));
            if wants(&self.watched, &remote) {
                self.subscribe(&remote.track, true);
            }
            self.remotes.push(remote);
        }
    }

    fn subscribe(&mut self, track: &Track, subscribe: bool) {
        let tracks = vec![track.id.clone()];
        self.signal.send(Request::Subscription(UpdateSubscription {
            tracks: tracks.clone(),
            subscribe,
        }));
        if subscribe && track.kind == Kind::Video {
            // Browsers send several sizes. The smallest is all we can decode.
            self.signal.send(Request::TrackSetting(UpdateTrackSettings {
                tracks,
                disabled: false,
                quality: Quality::Low.into(),
            }));
        }
    }

    /// Get a video or no longer. Sound comes by itself.
    pub fn watch(&mut self, id: &str, watch: bool) {
        let changed = match watch {
            true => self.watched.insert(id.into()),
            false => self.watched.remove(id),
        };
        let remote = self.remotes.iter().find(|r| r.track.id == id);
        if let Some(track) = remote.map(|r| r.track.clone())
            && changed
        {
            self.subscribe(&track, watch);
        }
    }

    /// Send sound or a video of this size from now on. There is one of each.
    pub fn publish(&mut self, kind: Kind, size: (u32, u32)) {
        if self.locals.iter().any(|l| l.kind == kind) {
            return;
        }
        let mut number = [0; 8];
        getrandom::fill(&mut number).expect("no random numbers");
        let local = Local {
            kind,
            cid: number.iter().map(|b| format!("{b:02x}")).collect(),
            size,
            muted: false,
            info: None,
            mid: None,
        };
        // Before we have joined, this is lost and comes again then.
        self.signal.send(add_track(&local, self.encrypted));
        self.locals.push(local);
        self.look_for_bandwidth();
    }

    /// As long as there is a video to send.
    fn look_for_bandwidth(&mut self) {
        let mut locals = self.locals.iter();
        let wanted = match locals.any(|l| l.kind == Kind::Video && !l.muted) {
            true => BANDWIDTH,
            false => 0,
        };
        if let Some([send, _]) = &mut self.peers {
            send.look_for_bandwidth(wanted);
        }
    }

    /// The others are told that there is nothing to hear or to see.
    pub fn mute(&mut self, kind: Kind, muted: bool) {
        let Some(local) = self.locals.iter_mut().find(|l| l.kind == kind) else {
            return;
        };
        if std::mem::replace(&mut local.muted, muted) != muted
            && let Some(info) = &local.info
        {
            let sid = info.sid.clone();
            self.signal.send(Request::Mute(Mute { sid, muted }));
        }
        if kind == Kind::Video {
            self.incoherent = true;
            self.look_for_bandwidth();
        }
    }

    /// Whether packets get through on that side.
    pub fn is_up(&self, side: Side) -> bool {
        let peer = self.peers.as_ref().map(|p| &p[side as usize]);
        peer.is_some_and(|p| p.rtc.is_connected())
    }

    /// Get new connections, for example because the WiFi was away. `resume`: continue
    /// where we are. Otherwise the others see us leave and come again.
    pub fn reconnect(&mut self, resume: bool, now: Instant) {
        self.signal.reconnect(resume, now);
    }

    pub fn leave(&mut self) {
        self.signal.leave();
    }
}

fn wants(watched: &HashSet<String>, remote: &Remote) -> bool {
    remote.track.kind == Kind::Audio || watched.contains(&remote.track.id)
}

fn read_track(info: &TrackInfo, identity: &str) -> Option<Track> {
    let kind = match info.kind() {
        TrackType::Audio => Kind::Audio,
        TrackType::Video => Kind::Video,
        TrackType::Data => return None,
    };
    let source = info.source();
    Some(Track {
        id: info.sid.clone(),
        identity: identity.into(),
        kind,
        screen: matches!(
            source,
            TrackSource::ScreenShare | TrackSource::ScreenShareAudio
        ),
        muted: info.muted,
        size: (info.width, info.height),
        codec: match &*info.mime.to_ascii_lowercase() {
            "video/vp8" => Some(Codec::Vp8),
            "video/h264" => Some(Codec::H264),
            _ => None,
        },
    })
}

fn add_track(local: &Local, encrypted: bool) -> Request {
    let mut request = AddTrack {
        cid: local.cid.clone(),
        muted: local.muted,
        encryption: match encrypted {
            true => Encryption::Gcm.into(),
            false => Encryption::None.into(),
        },
        ..Default::default()
    };
    match local.kind {
        Kind::Audio => {
            request.name = "microphone".into();
            request.set_kind(TrackType::Audio);
            request.set_source(TrackSource::Microphone);
            request.disable_red = true;
        }
        Kind::Video => {
            request.name = "camera".into();
            request.set_kind(TrackType::Video);
            request.set_source(TrackSource::Camera);
            (request.width, request.height) = local.size;
            // One size only, which counts as the best one.
            request.layers = vec![VideoLayer {
                quality: Quality::High.into(),
                width: local.size.0,
                height: local.size.1,
                bitrate: 0,
            }];
            request.codecs = vec![SimulcastCodec {
                codec: "h264".into(),
                cid: local.cid.clone(),
            }];
        }
    }
    Request::AddTrack(request)
}
