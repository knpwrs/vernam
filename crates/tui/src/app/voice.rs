//! Voice messages and other audio, played and recorded as the GUI does
//! (`AppState::toggle_audio` and the composer's recorder, after Desktop's
//! `MessageAudio` and `AudioRecorder`), through the backend's
//! `signal_backend::audio` and `signal_backend::recorder`.
//!
//! Playing: one at a time, from the selected message, at Desktop's rates;
//! when one ends the chat's next audio plays (Desktop's consecutive
//! playback). Recording: `/record` in a chat, then Enter sends it and Esc
//! throws it away, for up to Desktop's hour.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use signal_backend::Command;
use signal_backend::audio::{self, Playback};
use signal_backend::recorder::{self, Recording};
use signal_store::{ConversationId, Direction, Message};

use super::{App, Msg};

/// How often the time and level are read while something plays or
/// records (the GUI reads each 50 and 100 ms; a terminal redraws less).
pub const POLL: Duration = Duration::from_millis(100);
/// Seen within this many seconds of the end, then stopped and rewound: it
/// finished, rather than being paused at the start (the GUI's `END_SLACK`).
const END_SLACK: f64 = 0.3;
/// Waveforms decoded at once.
const DECODING: usize = 2;

/// An audio file's waveform peaks (0 to 1) and its length in seconds.
pub type Wave = (Vec<f32>, f64);

/// The audio attachment being played (the GUI's `AudioPlaying`).
pub struct Playing {
    pub message_id: i64,
    pub index: usize,
    /// Who sent it ("You" for ours), for the status line's mini player.
    pub title: String,
    player: Box<dyn Playback>,
    pub rate: f32,
    /// Where it was when last seen playing: near the end, a stop is the end.
    last_position: f64,
}

impl Playing {
    pub fn is_playing(&self) -> bool {
        self.player.is_playing()
    }

    /// Where it is, and how long it is, in seconds.
    pub fn progress(&self) -> (f64, f64) {
        (self.player.position(), self.player.duration())
    }
}

/// What comes back from the threads and queries here.
pub enum VoiceMsg {
    /// A downloaded audio file's waveform (`None`: it couldn't be read).
    Waveform { path: PathBuf, wave: Option<Wave> },
    /// The chat's audio after `after`, to play next at `rate`.
    Next { rate: f32, next: Option<Message> },
}

pub struct Voice {
    pub playing: Option<Playing>,
    /// The open chat's downloaded audio, by file: its waveform, or `None`
    /// while it's decoded. Only the open chat's are kept.
    pub waves: HashMap<PathBuf, Option<Wave>>,
    /// Waveform threads still running, kept or not: a chat left doesn't
    /// stop its decodes, so this, not `waves`, bounds them.
    decoding: usize,
    /// A voice message being recorded in a chat, or stopped (at the hour,
    /// or when its chat was left) and waiting to be sent or thrown away.
    pub recording: Option<(ConversationId, Recording)>,
    /// What plays and records: the real ones, or in tests stand-ins that
    /// never touch the speakers or the microphone.
    pub(crate) open_audio: audio::Opener,
    pub(crate) start_recorder: recorder::StartRecorder,
    /// What the timeline last showed of the one playing, so it's laid out
    /// again only when that changes.
    shown: Option<(i64, usize, bool, usize, u64, u32)>,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            playing: None,
            waves: HashMap::new(),
            decoding: 0,
            recording: None,
            #[cfg(not(test))]
            open_audio: audio::open,
            #[cfg(test)]
            open_audio: audio::silent::open,
            #[cfg(not(test))]
            start_recorder: recorder::start_microphone,
            #[cfg(test)]
            start_recorder: no_microphone,
            shown: None,
        }
    }
}

#[cfg(test)]
fn no_microphone(_: &std::path::Path) -> anyhow::Result<Box<dyn recorder::Recorder>> {
    anyhow::bail!("no microphone in tests")
}

impl Drop for Voice {
    /// A recording never sent goes with the app.
    fn drop(&mut self) {
        if let Some((_, recording)) = self.recording.take() {
            let path = recording.path.clone();
            drop(recording);
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Voice {
    /// Something changes on its own: time playing, or a recording's.
    pub fn busy(&self) -> bool {
        self.playing.as_ref().is_some_and(Playing::is_playing) || self.recording.as_ref().is_some_and(|(_, r)| !r.stopped)
    }

    /// Stops whatever records and keeps it in its chat to send: answering a
    /// call needs the microphone (Desktop's `acceptCall`, commit 1921b18e).
    pub fn keep_recording(&mut self) {
        if let Some((_, recording)) = self.recording.as_mut().filter(|(_, r)| !r.stopped) {
            recording.stop();
        }
    }

    /// A voice message records (not a stopped one waiting): no call starts
    /// meanwhile (the GUI's `recording_voice`, Desktop's `startCallingLobby`).
    pub fn recording_live(&self) -> bool {
        self.recording.as_ref().is_some_and(|(_, r)| !r.stopped)
    }

    /// The recording in `chat`, if there's one.
    pub fn recording_in(&self, chat: &ConversationId) -> Option<&Recording> {
        self.recording.as_ref().filter(|(at, _)| at == chat).map(|(_, r)| r)
    }
}

/// A message's first audio attachment, what plays from it (the GUI's
/// `next_playable`, which needn't be downloaded here).
pub fn audio_of(message: &Message) -> Option<(usize, &signal_store::AttachmentMeta)> {
    if message.deleted || message.view_once.is_some() {
        return None;
    }
    message.attachments.iter().enumerate().find(|(_, a)| a.content_type.starts_with("audio/"))
}

impl App {
    /// The selected message's audio: played, or paused when it's the one
    /// playing; downloaded first when it isn't here (the GUI's button).
    pub(super) fn toggle_message_audio(&mut self, message: &Message) {
        let Some((index, attachment)) = audio_of(message) else { return };
        if let Some(playing) = self.voice.playing.as_ref().filter(|p| p.message_id == message.id && p.index == index) {
            if playing.player.is_playing() {
                playing.player.pause();
            } else {
                playing.player.play();
            }
            return self.audio_changed();
        }
        let Some(path) = attachment.local_path.clone() else {
            // As the GUI holds a message request's attachments until it's accepted.
            if self.open_conversation().is_some_and(|c| !c.accepted) {
                return self.say("Accept the message request first (/accept)");
            }
            if let Some(chat) = self.chat.as_mut() {
                chat.fetched.insert((message.id, index));
                chat.changed();
            }
            self.send(Command::FetchAttachment { message_id: message.id, index });
            return self.say("Downloading…");
        };
        let title = self.audio_title(message);
        self.start_audio(message.id, index, PathBuf::from(path), title, 1.);
    }

    fn audio_title(&self, message: &Message) -> String {
        match message.direction {
            Direction::Outgoing => "You".to_owned(),
            Direction::Incoming => message.author_name.clone().unwrap_or_else(|| "Unknown".into()),
        }
    }

    fn start_audio(&mut self, message_id: i64, index: usize, path: PathBuf, title: String, rate: f32) {
        // The one playing stops first.
        self.voice.playing = None;
        let player = match (self.voice.open_audio)(&path) {
            Ok(player) => player,
            Err(error) => return self.say(format!("Couldn't play it: {error:#}")),
        };
        if rate != 1. {
            player.set_rate(rate);
        }
        player.play();
        // A voice message played is viewed (Desktop's `markViewed` from its
        // voice notes player); the backend sends the receipt once.
        self.send(Command::MarkViewed { message_id });
        self.voice.playing = Some(Playing { message_id, index, title, player, rate, last_position: 0. });
        self.audio_changed();
    }

    /// The timeline's audio rows show it at once, not at the next tick.
    fn audio_changed(&mut self) {
        if let Some(chat) = self.chat.as_mut() {
            chat.changed();
        }
    }

    /// Desktop's rate button: 1×, 1.5×, 2×, 0.5×.
    pub(super) fn cycle_audio_rate(&mut self) {
        if let Some(playing) = &mut self.voice.playing {
            playing.rate = audio::next_rate(playing.rate);
            playing.player.set_rate(playing.rate);
            self.audio_changed();
        }
    }

    /// Stops what's playing (the mini player's close); false when nothing was.
    pub(super) fn stop_audio(&mut self) -> bool {
        let stopped = self.voice.playing.take().is_some();
        if stopped {
            self.audio_changed();
        }
        stopped
    }

    /// `/record`: Desktop's microphone button, in the open chat.
    pub(super) fn start_recording(&mut self) {
        let Some(conversation) = self.chat.as_ref().map(|chat| chat.id.clone()) else { return self.say("Open a chat first") };
        if let Some(why) = self.cant_send() {
            return self.say(why);
        }
        if matches!(self.composing(), Some(crate::actions::Composing::Edit(_))) {
            return self.say("Finish the edit first");
        }
        if let Some((at, recording)) = &self.voice.recording {
            let what = if recording.stopped { "A voice message waits to be sent" } else { "Already recording" };
            let here = if *at == conversation { "" } else { " in another chat" };
            return self.say(format!("{what}{here}"));
        }
        let path = recorder::new_path();
        let recorder = match (self.voice.start_recorder)(&path) {
            Ok(recorder) => recorder,
            Err(error) => {
                tracing::warn!(%error, "couldn't start recording");
                let _ = std::fs::remove_file(&path);
                return self.say("There was an error with the voice recorder.");
            }
        };
        // One sound at a time.
        if let Some(playing) = &self.voice.playing {
            playing.player.pause();
        }
        self.stop_typing();
        self.typeahead = None;
        self.voice.recording = Some((conversation, Recording::new(path, recorder)));
        self.set_focus(super::Focus::Composer);
        self.say("Voice messages are limited to one hour.");
    }

    /// Keys in the composer while its chat has a recording: Enter sends it,
    /// Esc throws it away; nothing is typed meanwhile. False when there's
    /// no recording here, for the composer to handle the key.
    pub(super) fn on_recording_key(&mut self, key: ratatui::crossterm::event::KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;
        let Some(chat) = self.chat.as_ref().map(|chat| chat.id.clone()) else { return false };
        if self.voice.recording_in(&chat).is_none() {
            return false;
        }
        match key.code {
            KeyCode::Enter => self.send_recording(),
            KeyCode::Esc => self.cancel_recording(),
            _ => {}
        }
        true
    }

    fn cancel_recording(&mut self) {
        if let Some((_, recording)) = self.voice.recording.take() {
            let path = recording.path.clone();
            drop(recording);
            let _ = std::fs::remove_file(path);
        }
    }

    /// Sends the recording as a voice message, replying if a reply was
    /// being written (the GUI's `send_recording`).
    fn send_recording(&mut self) {
        let Some(conversation) = self.voice.recording.as_ref().map(|(chat, _)| chat.clone()) else { return };
        if let Some(why) = self.cant_send() {
            return self.say(why);
        }
        // Asked once; Enter again while the warning shows sends anyway.
        if !self.safety_numbers_confirmed("/record") {
            return;
        }
        let Some((_, mut recording)) = self.voice.recording.take() else { return };
        recording.stop();
        let path = recording.path.clone();
        drop(recording);
        let bytes = std::fs::read(&path);
        let _ = std::fs::remove_file(&path);
        let bytes = match bytes {
            Ok(bytes) if !bytes.is_empty() => bytes,
            result => {
                tracing::warn!(error = ?result.err(), "the recording is empty or unreadable");
                return self.say("There was an error with the voice recorder.");
            }
        };
        let quote = self.replying_to();
        self.send(Command::SendFile {
            conversation,
            file: signal_backend::OutgoingFile { bytes: std::sync::Arc::new(bytes), file_name: recorder::FILE_NAME.into(), voice: true },
            caption: String::new(),
            quote,
            mentions: Vec::new(),
            styles: Vec::new(),
        });
        if quote.is_some() {
            self.composing = None;
        }
        self.to_latest();
    }

    /// Between events: what plays ending (and the next starting), the
    /// recording's level and limit, and the open chat's waveforms.
    pub(super) fn voice_tick(&mut self) {
        let mut ended = None;
        if let Some(playing) = &mut self.voice.playing {
            if playing.player.is_playing() {
                playing.last_position = playing.player.position();
            } else if playing.player.position() <= 0. && playing.last_position >= playing.player.duration() - END_SLACK {
                // At the end it stops by itself (and rewinds): done. Paused
                // (anywhere, the start too), it waits.
                ended = Some((playing.message_id, playing.rate));
            }
        }
        if let Some((after, rate)) = ended {
            self.voice.playing = None;
            // Desktop's consecutive playback (`messageAudioEnded`): the
            // chat's next audio, at the same rate, if it's downloaded.
            let db = self.backend.db().clone();
            self.query(async move { db.next_audio(after).await.ok().flatten() }, move |next| Msg::Voice(VoiceMsg::Next { rate, next }));
        }
        let open = self.chat.as_ref().map(|chat| chat.id.clone());
        if let Some((chat, recording)) = &mut self.voice.recording {
            if open.as_ref() != Some(chat) && !recording.stopped {
                // Left its chat: kept as a draft there (the GUI's
                // `save_draft_recording`).
                recording.stop();
            } else if recording.tick() {
                self.say("Voice message recording stopped because the maximum time limit was reached.");
            }
        }
        self.decode_waveforms();
        let shown = self.voice.playing.as_ref().map(|p| {
            let (position, duration) = p.progress();
            let played = if duration > 0. { (position / duration * audio::BARS as f64) as usize } else { 0 };
            (p.message_id, p.index, p.is_playing(), played, (duration - position).max(0.).round() as u64, (p.rate * 10.) as u32)
        });
        if shown != self.voice.shown {
            self.voice.shown = shown;
            if let Some(chat) = self.chat.as_mut() {
                chat.changed();
            }
        }
    }

    /// Decodes the waveforms of the open chat's downloaded audio, a few at
    /// a time, and forgets those of other chats.
    fn decode_waveforms(&mut self) {
        let wanted: Vec<PathBuf> = self
            .chat
            .iter()
            .flat_map(|chat| &chat.messages)
            .filter_map(audio_of)
            .filter_map(|(_, a)| a.local_path.as_ref().map(PathBuf::from))
            .collect();
        self.voice.waves.retain(|path, _| wanted.contains(path));
        for path in wanted {
            if self.voice.decoding >= DECODING {
                break;
            }
            if self.voice.waves.contains_key(&path) {
                continue;
            }
            let path_key = path.clone();
            let tx = self.tx.clone();
            let spawned = std::thread::Builder::new().name("waveform".into()).spawn(move || {
                let wave = audio::waveform(&path)
                    .inspect_err(|error| tracing::warn!(error = %format!("{error:#}"), "couldn't read an audio file's waveform"))
                    .ok();
                let _ = tx.send(Msg::Voice(VoiceMsg::Waveform { path, wave }));
            });
            if spawned.is_err() {
                break;
            }
            self.voice.waves.insert(path_key, None);
            self.voice.decoding += 1;
        }
    }

    pub(super) fn on_voice(&mut self, msg: VoiceMsg) {
        match msg {
            VoiceMsg::Waveform { path, wave } => {
                self.voice.decoding = self.voice.decoding.saturating_sub(1);
                // Forgotten meanwhile (another chat): not kept.
                if let Some(entry) = self.voice.waves.get_mut(&path) {
                    // One that can't be read shows flat, and isn't tried again.
                    *entry = Some(wave.unwrap_or_else(|| (vec![0.; audio::BARS], 0.)));
                    if let Some(chat) = self.chat.as_mut() {
                        chat.changed();
                    }
                }
            }
            VoiceMsg::Next { rate, next } => {
                // Something else started meanwhile: it stays.
                if self.voice.playing.is_some() {
                    return;
                }
                let Some(next) = next else { return };
                let Some((index, path)) = audio_of(&next).and_then(|(ix, a)| Some((ix, PathBuf::from(a.local_path.clone()?)))) else { return };
                let title = self.audio_title(&next);
                self.start_audio(next.id, index, path, title, rate);
            }
        }
    }
}

impl App {
    /// The chat went: so does a recording in it.
    pub(super) fn drop_recording_in(&mut self, chat: &ConversationId) {
        if self.voice.recording.as_ref().is_some_and(|(at, _)| at == chat) {
            self.cancel_recording();
        }
    }
}
