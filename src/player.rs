//! VibeLC's side of the mpv core. [`State`] is filled only from mpv's property notifications;
//! mpv owns playback and the playlist, so nothing here mirrors them.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::sync::Arc;

use crate::audio_filters::af_chain;
use crate::mpv::{Api, Error, Mpv, Node, Value};
use crate::settings::{LoopMode, Settings};

/// Properties shown in the UI; mpv reports every change.
const OBSERVED: &[&str] = &[
    "path",
    "media-title",
    "idle-active",
    "pause",
    "duration",
    "volume",
    "mute",
    "speed",
    "track-list",
    "chapter-list",
    "chapter",
    "playlist",
    "hwdec-current",
    "video-params",
    "vo-configured",
    "seekable",
    "cache-buffering-state",
    "demuxer-via-network",
    "ab-loop-a",
    "ab-loop-b",
    "audio-delay",
    "sub-delay",
    "sub-scale",
    "video-aspect-override",
    "video-rotate",
    "panscan",
    "deinterlace",
    "audio-device",
    "audio-device-list",
    "metadata",
    "file-format",
    "file-size",
    "brightness",
    "contrast",
    "saturation",
    "gamma",
    "hue",
    "mpv-version",
];

/// Properties that change with every frame; read once a second while something shows them.
pub const POLLED: &[&str] = &[
    "estimated-vf-fps",
    "frame-drop-count",
    "decoder-frame-drop-count",
    "video-bitrate",
    "audio-bitrate",
    "avsync",
    "demuxer-cache-state",
];

/// Aspect ratios offered besides the file's own.
pub const ASPECTS: &[&str] = &["16:9", "4:3", "1:1", "16:10", "2.21:1", "2.35:1", "2.39:1", "5:4"];

#[derive(Default)]
pub struct State {
    pub path: Option<String>,
    pub title: Option<String>,
    pub idle: bool,
    pub paused: bool,
    pub time: Option<f64>,
    pub duration: Option<f64>,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub tracks: Node,
    pub chapters: Node,
    pub chapter: Option<i64>,
    pub playlist: Node,
    pub hwdec: Option<String>,
    pub video_params: Node,
    pub has_video: bool,
    pub seekable: bool,
    /// Percentage, while playback waits for a network stream.
    pub buffering: Option<i64>,
    pub network: bool,
    pub ab_loop: (Option<f64>, Option<f64>),
    pub audio_delay: f64,
    pub sub_delay: f64,
    pub sub_scale: f64,
    pub aspect: Option<f64>,
    pub rotate: i64,
    pub panscan: f64,
    pub deinterlace: bool,
    pub audio_device: String,
    pub audio_devices: Node,
    pub metadata: Node,
    pub file_format: Option<String>,
    pub file_size: Option<i64>,
    /// brightness, contrast, saturation, gamma, hue (-100..100).
    pub picture: [i64; 5],
    pub mpv_version: String,
    /// Latest values of [`POLLED`], in that order.
    pub polled: [Node; POLLED.len()],
}

pub const PICTURE: [&str; 5] = ["brightness", "contrast", "saturation", "gamma", "hue"];

impl State {
    pub fn apply(&mut self, name: &str, v: Node) {
        let string = |v: &Node| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        match name {
            "path" => self.path = string(&v),
            "media-title" => self.title = string(&v),
            "idle-active" => self.idle = v.as_bool().unwrap_or(false),
            "pause" => self.paused = v.as_bool().unwrap_or(false),
            "time-pos" => self.time = v.as_f64(),
            "duration" => self.duration = v.as_f64(),
            "volume" => self.volume = v.as_f64().unwrap_or(100.0),
            "mute" => self.muted = v.as_bool().unwrap_or(false),
            "speed" => self.speed = v.as_f64().unwrap_or(1.0),
            "track-list" => self.tracks = v,
            "chapter-list" => self.chapters = v,
            "chapter" => self.chapter = v.as_i64().filter(|c| *c >= 0),
            "playlist" => self.playlist = v,
            "hwdec-current" => self.hwdec = string(&v).filter(|h| h != "no"),
            "video-params" => self.video_params = v,
            "vo-configured" => self.has_video = v.as_bool().unwrap_or(false),
            "seekable" => self.seekable = v.as_bool().unwrap_or(false),
            // 100 is also the value when nothing waits.
            "cache-buffering-state" => self.buffering = v.as_i64().filter(|p| *p < 100),
            "demuxer-via-network" => self.network = v.as_bool().unwrap_or(false),
            "ab-loop-a" => self.ab_loop.0 = v.as_f64(),
            "ab-loop-b" => self.ab_loop.1 = v.as_f64(),
            "audio-delay" => self.audio_delay = v.as_f64().unwrap_or(0.0),
            "sub-delay" => self.sub_delay = v.as_f64().unwrap_or(0.0),
            "sub-scale" => self.sub_scale = v.as_f64().unwrap_or(1.0),
            "video-aspect-override" => self.aspect = v.as_f64().filter(|a| *a > 0.0),
            "video-rotate" => self.rotate = v.as_i64().unwrap_or(0),
            "panscan" => self.panscan = v.as_f64().unwrap_or(0.0),
            "deinterlace" => self.deinterlace = v.as_bool().unwrap_or(false),
            "audio-device" => self.audio_device = string(&v).unwrap_or_default(),
            "audio-device-list" => self.audio_devices = v,
            "metadata" => self.metadata = v,
            "file-format" => self.file_format = string(&v),
            "file-size" => self.file_size = v.as_i64(),
            "mpv-version" => self.mpv_version = string(&v).unwrap_or_default(),
            _ => {
                if let Some(i) = PICTURE.iter().position(|p| *p == name) {
                    self.picture[i] = v.as_i64().unwrap_or(0);
                } else if let Some(i) = POLLED.iter().position(|p| *p == name) {
                    self.polled[i] = v;
                }
            }
        }
    }

    pub fn polled(&self, name: &str) -> &Node {
        POLLED.iter().position(|p| *p == name).map_or(&Node::None, |i| &self.polled[i])
    }

    /// Tracks of one type ("video", "audio" or "sub").
    pub fn tracks_of<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.tracks.items().iter().filter(move |t| t.str_of("type") == Some(kind))
    }

    /// Id of the selected track of a type.
    pub fn selected(&self, kind: &str) -> Option<i64> {
        self.tracks_of(kind).find(|t| t.bool_of("selected") == Some(true)).and_then(|t| t.i64_of("id"))
    }

    /// The picture's display size, after aspect correction and rotation.
    pub fn video_size(&self) -> Option<(f64, f64)> {
        let (w, h) = (self.video_params.f64_of("dw")?, self.video_params.f64_of("dh")?);
        let rotated = self.video_params.i64_of("rotate").unwrap_or(0) % 180 != 0;
        (w > 0.0 && h > 0.0).then_some(if rotated { (h, w) } else { (w, h) })
    }

    pub fn is_playing(&self) -> bool {
        !self.idle && !self.paused && self.path.is_some()
    }

    /// Whether new video frames keep coming: a still picture, such as an album cover, is one frame.
    pub fn is_playing_video(&self) -> bool {
        let moving = |t: &Node| t.bool_of("selected") == Some(true) && t.bool_of("image") != Some(true);
        self.is_playing() && self.has_video && self.tracks_of("video").any(moving)
    }
}

/// "English tone [eng]" or "Track 2 [nor]", for menus.
pub fn track_label(t: &Node) -> String {
    let mut s = t.str_of("title").map_or_else(|| format!("Track {}", t.i64_of("id").unwrap_or(0)), str::to_owned);
    if let Some(lang) = t.str_of("lang").filter(|l| *l != "und") {
        s.push_str(&format!(" [{lang}]"));
    }
    if t.bool_of("external") == Some(true) {
        s.push_str(" (external)");
    }
    s
}

/// Reply ids for commands whose failure the user should see.
pub const REPLY_SNAPSHOT: u64 = 1;
pub const REPLY_SUBTITLE: u64 = 2;
pub const REPLY_FRAME_STEP: u64 = 3;
pub const REPLY_LOAD: u64 = 4;

/// Load commands sent at once: mpv holds 1000 unread replies and events, and refuses commands
/// beyond that.
const LOAD_BATCH: usize = 500;

pub struct Player {
    pub mpv: Mpv,
    pub state: State,
    /// Load commands still to send, and the number sent that mpv has not replied to.
    queue: VecDeque<[OsString; 3]>,
    loading: usize,
}

impl Player {
    pub fn new(api: Arc<Api>, settings: &Settings, hwdec: &str) -> Result<Player, Error> {
        let options = core_options(settings, hwdec);
        let options: Vec<(&str, &str)> = options.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let mpv = Mpv::new(api, &options)?;
        for name in OBSERVED {
            mpv.observe(name)?;
        }
        let state = State { volume: settings.volume, speed: 1.0, idle: true, ..Default::default() };
        Ok(Player { mpv, state, queue: VecDeque::new(), loading: 0 })
    }

    /// Queues a command; failures are logged, or reported through `Event::Reply` for `id` > 0.
    pub fn command_id(&self, id: u64, args: &[impl AsRef<OsStr>]) {
        if let Err(e) = self.mpv.command_async(id, args) {
            log::warn!("mpv command {:?}: {e}", args.first().map(|a| a.as_ref().to_string_lossy()));
        }
    }

    pub fn command(&self, args: &[impl AsRef<OsStr>]) {
        self.command_id(0, args);
    }

    pub fn set<'a>(&self, name: &str, value: impl Into<Value<'a>>) {
        if let Err(e) = self.mpv.set_property_async(0, name, value) {
            log::warn!("mpv property {name}: {e}");
        }
    }

    /// Loads media (files, folders already expanded, URLs or playlist files), replacing the
    /// playlist or appending to it.
    pub fn load(&mut self, items: &[impl AsRef<OsStr>], append: bool) {
        if !append {
            self.queue.clear();
        }
        for (i, item) in items.iter().enumerate() {
            let item = item.as_ref();
            // An .m3u8 URL is most often an HLS stream, which only loadfile plays.
            let url = item.to_str().is_some_and(crate::media::is_url);
            let list = !url && crate::media::is_playlist_file(std::path::Path::new(item));
            let cmd = if list { "loadlist" } else { "loadfile" };
            let mode = if append || i > 0 { "append-play" } else { "replace" };
            self.queue.push_back([cmd.into(), item.into(), mode.into()]);
        }
        self.load_batch();
    }

    /// Sends the next load commands once the previous ones are done. A playlist file ends its
    /// batch: mpv reads it on another thread and would run the commands after it first.
    fn load_batch(&mut self) {
        if self.loading > 0 {
            return;
        }
        while self.loading < LOAD_BATCH
            && let Some(cmd) = self.queue.pop_front()
        {
            if let Err(e) = self.mpv.command_async(REPLY_LOAD, &cmd) {
                log::warn!("mpv command {cmd:?}: {e}");
                continue;
            }
            self.loading += 1;
            if cmd[0] == "loadlist" {
                break;
            }
        }
    }

    /// To be called for each reply to `REPLY_LOAD`.
    pub fn on_loaded(&mut self) {
        self.loading -= 1;
        self.load_batch();
    }

    /// Stops and empties the playlist.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.command(&["stop"]);
    }

    pub fn play_pause(&self) {
        let s = &self.state;
        if s.idle {
            if !s.playlist.items().is_empty() {
                let index = s.playlist.items().iter().position(|e| e.bool_of("current") == Some(true)).unwrap_or(0);
                self.command(&["playlist-play-index", &index.to_string()]);
            }
        } else {
            self.set("pause", !s.paused);
        }
    }

    pub fn set_loop(&self, mode: LoopMode) {
        self.set("loop-file", if mode == LoopMode::One { "inf" } else { "no" });
        self.set("loop-playlist", if mode == LoopMode::All { "inf" } else { "no" });
    }

    pub fn apply_audio_filters(&self, settings: &Settings) {
        self.set("af", af_chain(&settings.equalizer, settings.stereo_mode, settings.normalize_volume).as_str());
    }

    pub fn apply_profile(&self, settings: &Settings) {
        for (name, value) in settings.profile.mpv_options() {
            self.set(name, value);
        }
    }
}

/// mpv's built-in scripts each start a Lua VM and a thread; VibeLC draws its own interface and
/// uses none of them (ytdl, for URLs, stays). Options are set to "no".
pub const UNUSED_SCRIPTS: [&str; 7] = [
    "load-stats-overlay",
    "load-console",
    "load-select",
    "load-commands",
    "load-context-menu",
    "load-positioning",
    "load-auto-profiles",
];

/// mpv options at start-up. libmpv already defaults to no config files, no terminal, no
/// built-in key bindings and idle mode.
fn core_options(s: &Settings, hwdec: &str) -> Vec<(&'static str, String)> {
    let yes_no = |b: bool| if b { "yes" } else { "no" }.to_string();
    let screenshots = s
        .screenshot_folder
        .clone()
        .or_else(|| directories::UserDirs::new().and_then(|d| d.picture_dir().map(|p| p.to_path_buf())))
        .map(|p| p.to_string_lossy().into_owned());
    let mut o = vec![
        ("vo", "libmpv".to_string()),
        ("hwdec", hwdec.to_string()),
        // While the graphics card decodes, FFmpeg's threads (mpv's default is 4) only parse the
        // stream; with one, the same CPU time and 4 fewer threads, and 4K HEVC peaks 70 MB lower.
        // Software decoding keeps vd-lavc-threads, FFmpeg's choice. Older libmpv just warns.
        ("hwdec-threads", "1".to_string()),
        // mpv's list plus MPEG-2 and WMV 9 (HD TV recordings, camcorders, DVDs), as VLC does and
        // mpv did. MPEG-4 Part 2 stays in software: cheap there, and badly handled by GPUs. The
        // rest of mpv's list only has Vulkan or macOS decoders, which VibeLC's OpenGL output can't use.
        ("hwdec-codecs", "h264,hevc,vp8,vp9,av1,vc1,wmv3,mpeg2video".to_string()),
        // Frames decoded in software (or copied back from the GPU) go up through pixel buffers,
        // as VLC does: one plain copy, then the GPU's, instead of the driver's CPU upload.
        ("opengl-pbo", "yes".to_string()),
        // Software decoding is lighter: FFmpeg's non-bit-exact shortcuts, and no deblocking of the
        // frames no other frame refers to (H.264, HEVC). Not framedrop=decoder: once behind, it
        // dropped over a thousand frames of a 4K clip that plays smoothly without it.
        ("vd-lavc-fast", "yes".to_string()),
        ("vd-lavc-skiploopfilter", "nonref".to_string()),
        // Render calls return at once and frames are signalled when due, not 50 ms early.
        ("video-timing-offset", "0".to_string()),
        // VibeLC draws its own OSD; subtitles stay inside the picture, not under the controls.
        ("osd-level", "0".to_string()),
        ("sub-use-margins", "no".to_string()),
        ("sub-auto", "fuzzy".to_string()),
        ("ytdl", "yes".to_string()),
        ("reset-on-next-file", "pause".to_string()),
        ("volume-max", "125".to_string()),
        ("volume", s.volume.to_string()),
        ("mute", yes_no(s.muted)),
        ("sub-scale", s.subtitle_scale.to_string()),
        ("alang", s.audio_languages.clone()),
        ("slang", s.subtitle_languages.clone()),
        ("af", af_chain(&s.equalizer, s.stereo_mode, s.normalize_volume)),
        ("loop-file", (if s.loop_mode == LoopMode::One { "inf" } else { "no" }).to_string()),
        ("loop-playlist", (if s.loop_mode == LoopMode::All { "inf" } else { "no" }).to_string()),
        ("screenshot-template", "%F-%wH.%wM.%wS.%wT".to_string()),
        ("audio-client-name", "VibeLC".to_string()),
    ];
    if let Some(dir) = screenshots {
        o.push(("screenshot-directory", dir));
    }
    o.extend(UNUSED_SCRIPTS.map(|s| (s, "no".to_string())));
    // Compiled shaders are kept between runs (with no config, mpv would keep none): the Direct3D
    // renderer otherwise compiles them all again at each start.
    if let Some(dir) = crate::settings::config_dir() {
        o.push(("gpu-shader-cache-dir", dir.join("shader-cache").to_string_lossy().into_owned()));
    }
    // PulseAudio (and PipeWire's Pulse server) then refills twice as rarely as with mpv's 100 ms,
    // which halves the audio threads' CPU time. Volume and equalizer changes lag by up to 0.2 s.
    #[cfg(target_os = "linux")]
    o.push(("pulse-buffer", "200".to_string()));
    o.extend(s.profile.mpv_options().map(|(k, v)| (k, v.to_string())));
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mpv::Event;
    use std::time::{Duration, Instant};

    fn fixture(name: &str) -> String {
        format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    /// A headless player, or `None` (test skipped) when libmpv isn't installed, unless
    /// `VIBELC_REQUIRE_LIBMPV` is set.
    fn headless() -> Option<Player> {
        let api = match Api::load() {
            Ok(api) => Arc::new(api),
            Err(e) if std::env::var_os("VIBELC_REQUIRE_LIBMPV").is_none() => {
                eprintln!("skipped, libmpv not available: {e}");
                return None;
            }
            Err(e) => panic!("{e}"),
        };
        let mpv = Mpv::new(api, &[("vo", "null"), ("ao", "null"), ("pause", "yes")]).unwrap();
        for name in OBSERVED {
            mpv.observe(name).unwrap();
        }
        let state = State { idle: true, ..Default::default() };
        Some(Player { mpv, state, queue: VecDeque::new(), loading: 0 })
    }

    /// Processes events until `done` holds for the state, failing after 10 s.
    fn wait(p: &mut Player, what: &str, done: impl Fn(&State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(&p.state) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            match p.mpv.next_event(0.1) {
                Some(Event::PropertyChange { name, value }) => p.state.apply(&name, value),
                Some(Event::Reply { id, error }) => {
                    assert!(error >= 0, "{}", p.mpv.error_message(error));
                    if id == REPLY_LOAD {
                        p.on_loaded();
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn plays_fixture_with_tracks_chapters_and_playlist() {
        let Some(mut p) = headless() else { return };
        p.load(&[fixture("av.mkv"), fixture("second.mp4")], false);
        wait(&mut p, "first file", |s| {
            s.duration.is_some()
                && s.tracks_of("sub").count() == 1
                && !s.chapters.items().is_empty()
                && s.video_size().is_some()
        });
        let s = &p.state;
        assert_eq!(s.title.as_deref(), Some("VibeLC fixture"));
        assert!((s.duration.unwrap() - 3.0).abs() < 0.1);
        let audio: Vec<String> = s.tracks_of("audio").map(track_label).collect();
        assert_eq!(audio, ["English tone [eng]", "Norwegian tone [nor]"]);
        assert_eq!(s.chapters.items().len(), 2);
        assert_eq!(s.video_size(), Some((320.0, 180.0)));

        p.command(&["set", "aid", "2"]);
        wait(&mut p, "audio track 2", |s| s.selected("audio") == Some(2));
        p.command(&["sub-add", &fixture("extra.srt")]);
        wait(&mut p, "external subtitle", |s| s.tracks_of("sub").count() == 2 && s.selected("sub") == Some(2));

        // Stop keeps the playlist; play resumes from the current entry.
        p.command(&["playlist-next"]);
        wait(&mut p, "second file", |s| s.title.as_deref() == Some("Second fixture"));
        p.command(&["stop", "keep-playlist"]);
        wait(&mut p, "idle", |s| s.idle && s.playlist.items().len() == 2);
        p.play_pause();
        wait(&mut p, "playing again", |s| !s.idle && s.title.as_deref() == Some("Second fixture"));
    }

    #[test]
    fn long_and_mixed_lists_load_completely_and_in_order() {
        let Some(mut p) = headless() else { return };
        // More than mpv's queue holds, with a playlist file in between.
        let list = std::env::temp_dir().join(format!("vibelc-load-test-{}.m3u", std::process::id()));
        std::fs::write(&list, "#EXTM3U\n/in-list-a.mkv\n/in-list-b.mkv\n").unwrap();
        let mut items = vec![fixture("av.mkv"), list.to_string_lossy().into_owned()];
        items.extend((0..1500).map(|i| format!("/{i}.mkv")));
        p.load(&items, false);
        wait(&mut p, "the whole playlist", |s| s.playlist.items().len() == 1503);
        let name = |i: usize| p.state.playlist.items()[i].str_of("filename").unwrap_or_default();
        assert!(name(0).ends_with("av.mkv") && name(1).ends_with("in-list-a.mkv"), "{} {}", name(0), name(1));
        assert!(name(3).ends_with("0.mkv") && name(1502).ends_with("1499.mkv"), "{} {}", name(3), name(1502));
        // A new list replaces what is still queued.
        p.load(&items, false);
        p.load(&[fixture("second.mp4")], false);
        wait(&mut p, "the new list only", |s| {
            s.title.as_deref() == Some("Second fixture") && s.playlist.items().len() == 1
        });
        std::fs::remove_file(&list).unwrap();
    }

    #[test]
    fn buffering_shows_only_while_waiting() {
        let mut s = State::default();
        for (percent, shown) in [(100, None), (30, Some(30)), (100, None)] {
            s.apply("cache-buffering-state", Node::Int(percent));
            assert_eq!(s.buffering, shown);
        }
    }

    #[test]
    fn a_cover_is_not_moving_video() {
        let track = |image| {
            let flag = |k: &str, v| (k.to_string(), Node::Flag(v));
            Node::Array(vec![Node::Map(vec![
                ("type".into(), Node::String("video".into())),
                flag("selected", true),
                flag("image", image),
            ])])
        };
        let mut s = State { path: Some("a.mp3".into()), has_video: true, tracks: track(true), ..Default::default() };
        assert!(!s.is_playing_video());
        s.tracks = track(false);
        assert!(s.is_playing_video());
    }

    #[test]
    fn every_audio_filter_setting_is_accepted() {
        use crate::audio_filters::{EQ_PRESETS, Equalizer, StereoMode};
        let Some(mut p) = headless() else { return };
        p.load(&[fixture("tone.ogg")], false);
        wait(&mut p, "audio file", |s| s.duration.is_some());
        for (i, mode) in StereoMode::ALL.iter().enumerate() {
            let preset = &EQ_PRESETS[i % EQ_PRESETS.len()];
            let eq = Equalizer { enabled: true, preamp_db: preset.preamp_db, gains_db: preset.gains_db };
            let chain = af_chain(&eq, *mode, i % 2 == 0);
            // A synchronous set fails if mpv can't build the filter graph.
            p.mpv.command(&["set", "af", &chain]).unwrap_or_else(|e| panic!("{chain}: {e}"));
        }
    }
}
