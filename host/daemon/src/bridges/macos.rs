use crate::bridges::artwork::{ArtworkCache, MAX_SOURCE_BYTES};
use crate::bridges::{
    input_source_to_language_code, output_with_timeout, ActiveWindowInfo, HardwareMetrics,
    MediaSnapshot, OsSensorBridge, PROBE_TIMEOUT,
};
use base64::Engine as _;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Default, Clone)]
struct CachedSensorTick {
    at: Option<Instant>,
    raw: Option<String>,
}

#[derive(Default, Clone)]
struct CachedMediaControl {
    at: Option<Instant>,
    snap: MediaSnapshot,
}

/// A track one of the player scripts reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptTrack {
    pub snap: MediaSnapshot,
    /// The player's own id for the track; empty when it gave none.
    pub track_id: String,
    /// Where the player's artwork can be downloaded (Spotify); empty otherwise.
    pub art_url: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Player {
    Music,
    Spotify,
}

#[derive(Default, Clone)]
struct CachedPlayerScripts {
    at: Option<Instant>,
    snap: Option<MediaSnapshot>,
}

/// Asks Music for its current track without launching it. Prints nothing when Music isn't running,
/// is stopped or has no track; otherwise one line of fields split by U+001F: state, title, artist,
/// album, duration in ms, position in ms, the track's id and an artwork URL (Spotify only). Times
/// are whole milliseconds so no locale decimal separator gets in the way.
const MUSIC_SCRIPT: &str = r#"
if application id "com.apple.Music" is not running then return ""
try
    tell application id "com.apple.Music"
        set pState to player state as text
        if pState is "stopped" then return ""
        set t to current track
        set us to character id 31
        set tid to ""
        try
            set tid to persistent ID of t
        end try
        return pState & us & (name of t) & us & (artist of t) & us & (album of t) & us & ((round ((duration of t) * 1000)) as text) & us & ((round (player position * 1000)) as text) & us & tid & us & ""
    end tell
on error
    return ""
end try
"#;

/// Writes the current Music track's first artwork, as the player stores it (usually JPEG or PNG),
/// to the file named by its argument. Prints `ok` when it wrote one. Music's scripting interface
/// hands images over only as raw data, which `osascript` can't print as plain bytes.
const MUSIC_ART_SCRIPT: &str = r#"
on run argv
    if application id "com.apple.Music" is not running then return ""
    try
        tell application id "com.apple.Music"
            set t to current track
            if (count of artworks of t) is 0 then return ""
            set d to raw data of artwork 1 of t
        end tell
        set f to open for access (POSIX file (item 1 of argv)) with write permission
        try
            set eof f to 0
            write d to f
        on error
            close access f
            return ""
        end try
        close access f
        return "ok"
    on error
        return ""
    end try
end run
"#;

/// The same for Spotify, whose track duration is already in milliseconds.
const SPOTIFY_SCRIPT: &str = r#"
if application id "com.spotify.client" is not running then return ""
try
    tell application id "com.spotify.client"
        set pState to player state as text
        if pState is "stopped" then return ""
        set t to current track
        set us to character id 31
        set tid to ""
        set artUrl to ""
        try
            set tid to id of t
        end try
        try
            set artUrl to artwork url of t
        end try
        return pState & us & (name of t) & us & (artist of t) & us & (album of t) & us & ((duration of t) as text) & us & ((round (player position * 1000)) as text) & us & tid & us & artUrl
    end tell
on error
    return ""
end try
"#;

pub struct MacOsBridge {
    last_hw: HardwareMetrics,
    cached_tick: CachedSensorTick,
    cached_mc: CachedMediaControl,
    cached_scripts: CachedPlayerScripts,
    prev_cpu_ticks: Option<[u64; 4]>,
    art: ArtworkCache,
    /// The artwork of the track the player scripts report, kept apart so the sources don't
    /// evict each other's image.
    script_art: ArtworkCache,
    /// The sensors helper to run; found next to the daemon when not set.
    helper: Option<String>,
}

impl Default for MacOsBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsBridge {
    pub fn new() -> Self {
        Self {
            last_hw: HardwareMetrics {
                cpu_pct: 0.0,
                mem_used_gb: 0.0,
                mem_total_gb: 0.0,
                gpu_pct: 0.0,
                vram_used_gb: None,
                vram_total_gb: None,
                gpu_unified_mem: false,
                net_down: "0 KB/s".into(),
                net_up: "0 KB/s".into(),
            },
            cached_tick: CachedSensorTick::default(),
            cached_mc: CachedMediaControl::default(),
            cached_scripts: CachedPlayerScripts::default(),
            prev_cpu_ticks: None,
            art: ArtworkCache::default(),
            script_art: ArtworkCache::default(),
            helper: None,
        }
    }

    /// A bridge that runs the sensors helper at `helper`.
    pub fn with_helper(helper: &str) -> Self {
        Self {
            helper: Some(helper.to_string()),
            ..Self::new()
        }
    }

    fn helper_path(helper: &Option<String>) -> String {
        helper.clone().unwrap_or_else(Self::resolve_helper_path)
    }

    pub fn parse_vm_stat_gb(vm_stat_out: &str, total_bytes: u64) -> (f32, f32) {
        let total_gb = (total_bytes as f64) / (1024.0 * 1024.0 * 1024.0);
        let mut page_size: u64 = 16384;
        let mut active: u64 = 0;
        let mut wired: u64 = 0;
        let mut compressed: u64 = 0;
        for line in vm_stat_out.lines() {
            if let Some(pos) = line.find("page size of ") {
                if let Some(val) = line[pos + 13..].split_whitespace().next() {
                    if let Ok(ps) = val.parse::<u64>() {
                        page_size = ps;
                    }
                }
            } else if let Some((k, v)) = line.split_once(':') {
                let num = v.trim().trim_end_matches('.').parse::<u64>().unwrap_or(0);
                if k.contains("Pages active") {
                    active = num;
                } else if k.contains("Pages wired down") {
                    wired = num;
                } else if k.contains("Pages occupied by compressor") {
                    compressed = num;
                }
            }
        }
        let used_bytes = (active + wired + compressed) * page_size;
        let used_gb = (used_bytes as f64) / (1024.0 * 1024.0 * 1024.0);
        (used_gb as f32, total_gb as f32)
    }

    pub fn parse_frontmost_tsv(out: &str) -> Option<ActiveWindowInfo> {
        let parts: Vec<&str> = out.trim().split('\t').collect();
        if parts.is_empty() || parts[0].is_empty() {
            return None;
        }
        Some(ActiveWindowInfo {
            app_id: parts[0].to_string(),
            process_name: parts.get(1).copied().unwrap_or("").to_string(),
            window_title: parts.get(2).copied().unwrap_or("").to_string(),
        })
    }

    /// Parses what `keyglass-sensors --once` prints: the frontmost app, the active keyboard input
    /// source (`com.apple.keylayout.*`, not the preferred languages), media and hardware metrics.
    pub fn parse_macos_sensors_json(
        json_str: &str,
    ) -> (
        Option<ActiveWindowInfo>,
        Option<u32>,
        Option<MediaSnapshot>,
        Option<HardwareMetrics>,
    ) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(json_str) else {
            return (None, None, None, None);
        };
        let win = v.get("frontmostApp").and_then(|f| {
            let bid = f.get("bundleId").and_then(|x| x.as_str()).unwrap_or("");
            let name = f.get("name").and_then(|x| x.as_str()).unwrap_or("");
            if bid.is_empty() && name.is_empty() {
                None
            } else {
                Some(ActiveWindowInfo {
                    app_id: bid.to_string(),
                    process_name: name.to_string(),
                    window_title: String::new(),
                })
            }
        });
        let lang = v
            .get("inputSource")
            .and_then(|i| i.get("id"))
            .and_then(|x| x.as_str())
            .and_then(input_source_to_language_code);
        let media = v.get("media").and_then(|m| {
            let status = m.get("status").and_then(|x| x.as_str()).unwrap_or("");
            if status != "ok" {
                return None;
            }
            Some(MediaSnapshot {
                title: m
                    .get("title")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                artists: m
                    .get("artist")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                album: m
                    .get("album")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                length_s: m
                    .get("duration")
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0)
                    .max(0.0) as u32,
                played_s: m
                    .get("elapsed")
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0)
                    .max(0.0) as u32,
                playing: m.get("playing").and_then(|x| x.as_bool()).unwrap_or(false),
                artwork: None,
            })
        });
        let hw = v.get("hardware").map(|h| {
            let fmt_bps = crate::bridges::net::format_rate;
            let rx_bps = h.get("netRxBps").and_then(|x| x.as_u64()).unwrap_or(0);
            let tx_bps = h.get("netTxBps").and_then(|x| x.as_u64()).unwrap_or(0);
            HardwareMetrics {
                cpu_pct: h.get("cpuPct").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
                mem_used_gb: (h.get("memUsedMB").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1024.0)
                    as f32,
                mem_total_gb: (h.get("memTotalMB").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1024.0)
                    as f32,
                gpu_pct: h.get("gpuPct").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
                vram_used_gb: h
                    .get("vramUsedMB")
                    .and_then(|x| x.as_f64())
                    .map(|m| (m / 1024.0) as f32),
                vram_total_gb: h
                    .get("vramTotalMB")
                    .and_then(|x| x.as_f64())
                    .map(|m| (m / 1024.0) as f32),
                gpu_unified_mem: h
                    .get("gpuUnified")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false),
                net_down: fmt_bps(rx_bps),
                net_up: fmt_bps(tx_bps),
            }
        });
        (win, lang, media, hw)
    }

    fn resolve_helper_path() -> String {
        if let Ok(env_p) = std::env::var("KEYGLASS_MACOS_SENSORS_BIN") {
            if !env_p.is_empty() {
                return env_p;
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for name in ["keyglass-sensors", "macos_sensors"] {
                    let candidate = dir.join(name);
                    if candidate.is_file() {
                        return candidate.to_string_lossy().to_string();
                    }
                }
            }
        }
        "macos_sensors".to_string()
    }

    /// The id the helper gives the current track's artwork; empty when it has none.
    pub fn parse_artwork_id(json_str: &str) -> String {
        serde_json::from_str::<serde_json::Value>(json_str)
            .ok()
            .and_then(|v| {
                v.get("media")?
                    .get("artworkId")?
                    .as_str()
                    .map(str::to_string)
            })
            .unwrap_or_default()
    }

    /// The artwork bytes in what `keyglass-sensors --artwork` prints.
    pub fn parse_artwork(json_str: &str) -> Option<Vec<u8>> {
        let v = serde_json::from_str::<serde_json::Value>(json_str).ok()?;
        let b64 = v.get("media")?.get("artwork")?.as_str()?;
        base64::engine::general_purpose::STANDARD.decode(b64).ok()
    }

    /// Asks the helper for the current track's artwork.
    fn query_artwork(helper: &str) -> Option<Vec<u8>> {
        let out = output_with_timeout(Command::new(helper).arg("--artwork"), PROBE_TIMEOUT)
            .filter(|o| o.status.success())?;
        Self::parse_artwork(&String::from_utf8_lossy(&out.stdout))
    }

    fn query_macos_sensors_helper(&mut self) -> Option<String> {
        if let Some(at) = self.cached_tick.at {
            if at.elapsed() < Duration::from_millis(500) {
                return self.cached_tick.raw.clone();
            }
        }
        let helper = Self::helper_path(&self.helper);
        let raw = output_with_timeout(Command::new(helper).arg("--once"), PROBE_TIMEOUT)
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string());
        self.cached_tick = CachedSensorTick {
            at: Some(Instant::now()),
            raw: raw.clone(),
        };
        raw
    }

    /// Fallback for macOS 15.4+ / 26.x where Apple blocks direct `MediaRemote` calls from
    /// third-party binaries: invokes `media-control get` (which uses Apple's signed perl bridge).
    fn query_media_control(&mut self) -> Option<MediaSnapshot> {
        if let Some(at) = self.cached_mc.at {
            if at.elapsed() < Duration::from_millis(1200) {
                return (!self.cached_mc.snap.title.is_empty())
                    .then(|| self.cached_mc.snap.clone());
            }
        }
        let bin = match [
            "/opt/homebrew/bin/media-control",
            "/usr/local/bin/media-control",
            "media-control",
        ]
        .into_iter()
        .find(|p| !p.starts_with('/') || std::path::Path::new(p).is_file())
        {
            Some(b) => b,
            None => {
                self.cached_mc = CachedMediaControl {
                    at: Some(Instant::now()),
                    snap: MediaSnapshot::default(),
                };
                return None;
            }
        };

        let Some(out) =
            output_with_timeout(Command::new(bin).arg("get"), Duration::from_millis(1500))
                .filter(|o| o.status.success())
        else {
            self.cached_mc = CachedMediaControl {
                at: Some(Instant::now()),
                snap: MediaSnapshot::default(),
            };
            return None;
        };
        let txt = String::from_utf8_lossy(&out.stdout);
        let Some(v) = serde_json::from_str::<serde_json::Value>(txt.trim()).ok() else {
            self.cached_mc = CachedMediaControl {
                at: Some(Instant::now()),
                snap: MediaSnapshot::default(),
            };
            return None;
        };
        let title = v
            .get("title")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if title.is_empty() {
            self.cached_mc = CachedMediaControl {
                at: Some(Instant::now()),
                snap: MediaSnapshot::default(),
            };
            return None;
        }
        let playing = v
            .get("playing")
            .and_then(|x| x.as_bool())
            .unwrap_or_else(|| {
                v.get("playbackRate")
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0)
                    > 0.0
            });
        let duration = v
            .get("duration")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0)
            .max(0.0);
        let mut elapsed = v
            .get("elapsedTime")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0)
            .max(0.0);
        if playing {
            if let Some(ts_str) = v.get("timestamp").and_then(|x| x.as_str()) {
                if let Ok(ts) = time::OffsetDateTime::parse(
                    ts_str,
                    &time::format_description::well_known::Rfc3339,
                ) {
                    let now = time::OffsetDateTime::now_utc();
                    let delta = (now - ts).as_seconds_f64().max(0.0);
                    let rate = v
                        .get("playbackRate")
                        .and_then(|x| x.as_f64())
                        .unwrap_or(1.0)
                        .max(0.0);
                    elapsed = (elapsed + delta * rate).min(duration.max(elapsed));
                }
            }
        }
        let art_id = v
            .get("contentItemIdentifier")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&title);
        let art_b64 = v
            .get("artworkData")
            .and_then(|x| x.as_str())
            .map(str::to_string);
        let artwork = self.art.resolve(art_id, || {
            art_b64
                .as_deref()
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        });
        let snap = MediaSnapshot {
            title,
            artists: v
                .get("artist")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            album: v
                .get("album")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            length_s: duration.round() as u32,
            played_s: elapsed.round() as u32,
            playing,
            artwork,
        };
        self.cached_mc = CachedMediaControl {
            at: Some(Instant::now()),
            snap: snap.clone(),
        };
        Some(snap)
    }

    /// Parses one line of what `MUSIC_SCRIPT` / `SPOTIFY_SCRIPT` print. `None` when the player
    /// reported no track.
    pub fn parse_player_script_output(out: &str) -> Option<ScriptTrack> {
        let line = out.trim_matches(|c| c == '\n' || c == '\r');
        let f: Vec<&str> = line.split('\u{1f}').collect();
        if f.len() < 6 {
            return None;
        }
        let title = f[1].trim();
        if title.is_empty() {
            return None;
        }
        let ms = |s: &str| -> u32 {
            let v = s
                .trim()
                .replace(',', ".")
                .parse::<f64>()
                .unwrap_or(0.0)
                .max(0.0);
            (v / 1000.0).round() as u32
        };
        let length_s = ms(f[4]);
        let played_s = ms(f[5]);
        let field = |i: usize| f.get(i).map(|s| s.trim().to_string()).unwrap_or_default();
        Some(ScriptTrack {
            snap: MediaSnapshot {
                title: title.to_string(),
                artists: f[2].trim().to_string(),
                album: f[3].trim().to_string(),
                length_s,
                played_s: if length_s > 0 {
                    played_s.min(length_s)
                } else {
                    played_s
                },
                playing: f[0].trim().eq_ignore_ascii_case("playing"),
                artwork: None,
            },
            track_id: field(6),
            art_url: field(7),
        })
    }

    /// The key the artwork cache remembers a script track's art by: the player's track id, or
    /// the track's fields when it gave none.
    fn script_art_key(player: Player, t: &ScriptTrack) -> String {
        let p = match player {
            Player::Music => "music",
            Player::Spotify => "spotify",
        };
        if t.track_id.is_empty() {
            format!("{p}:{}|{}|{}", t.snap.title, t.snap.artists, t.snap.album)
        } else {
            format!("{p}:{}", t.track_id)
        }
    }

    /// The current Music track's artwork, through a temporary file.
    fn music_artwork() -> Option<Vec<u8>> {
        let path = std::env::temp_dir().join(format!("keyglass-music-art-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let ok = output_with_timeout(
            Command::new("/usr/bin/osascript")
                .args(["-e", MUSIC_ART_SCRIPT])
                .arg(&path),
            Duration::from_millis(3000),
        )
        .filter(|o| o.status.success())
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "ok");
        let bytes = ok
            .then(|| std::fs::metadata(&path).ok())
            .flatten()
            .filter(|m| m.is_file() && m.len() <= MAX_SOURCE_BYTES as u64)
            .and_then(|_| std::fs::read(&path).ok());
        let _ = std::fs::remove_file(&path);
        bytes.filter(|b| !b.is_empty())
    }

    /// Downloads artwork a player names by URL. Only `https` URLs are fetched.
    fn download_artwork(url: &str) -> Option<Vec<u8>> {
        use std::io::Read;
        if !url.starts_with("https://") {
            return None;
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .ok()?;
        let resp = client.get(url).send().ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let mut body = Vec::new();
        resp.take(MAX_SOURCE_BYTES as u64 + 1)
            .read_to_end(&mut body)
            .ok()?;
        (body.len() <= MAX_SOURCE_BYTES).then_some(body)
    }

    /// Fallback that needs nothing installed: asks Music and Spotify directly over Apple events.
    /// macOS 15.4+ withholds `MediaRemote` from third-party processes, so without this the
    /// widget reported nothing playing unless `media-control` happened to be installed. The first
    /// call makes macOS ask once for permission to control each player (Automation).
    fn query_player_scripts(&mut self) -> Option<MediaSnapshot> {
        if let Some(at) = self.cached_scripts.at {
            if at.elapsed() < Duration::from_millis(1200) {
                return self.cached_scripts.snap.clone();
            }
        }
        let run = |script: &str| {
            output_with_timeout(
                Command::new("/usr/bin/osascript").args(["-e", script]),
                Duration::from_millis(1500),
            )
            .filter(|o| o.status.success())
            .and_then(|o| Self::parse_player_script_output(&String::from_utf8_lossy(&o.stdout)))
        };
        let mut paused = None;
        let mut found = None;
        for (player, script) in [
            (Player::Music, MUSIC_SCRIPT),
            (Player::Spotify, SPOTIFY_SCRIPT),
        ] {
            match run(script) {
                Some(t) if t.snap.playing => {
                    found = Some((player, t));
                    break;
                }
                Some(t) => paused = paused.or(Some((player, t))),
                None => {}
            }
        }
        // The image is fetched once per track: the cache only calls the loader for a new key.
        let snap = found.or(paused).map(|(player, t)| {
            let key = Self::script_art_key(player, &t);
            let mut snap = t.snap;
            snap.artwork = self.script_art.resolve(&key, || match player {
                Player::Music => Self::music_artwork(),
                Player::Spotify => Self::download_artwork(&t.art_url),
            });
            snap
        });
        self.cached_scripts = CachedPlayerScripts {
            at: Some(Instant::now()),
            snap: snap.clone(),
        };
        snap
    }

    /// The first source that reports a playing track wins. When none does, the first one that
    /// named a (paused) track is used. Sources are asked lazily, so a playing track from the
    /// helper never spawns the fallbacks.
    fn choose_media(sources: impl Iterator<Item = Option<MediaSnapshot>>) -> MediaSnapshot {
        let mut paused: Option<MediaSnapshot> = None;
        for m in sources.flatten() {
            if m.title.is_empty() {
                continue;
            }
            if m.playing {
                return m;
            }
            paused = paused.or(Some(m));
        }
        paused.unwrap_or_default()
    }

    /// What the sensors helper reports (MediaRemote), with its artwork.
    fn helper_media(&mut self) -> Option<MediaSnapshot> {
        let raw = self.query_macos_sensors_helper()?;
        let (_, _, media, _) = Self::parse_macos_sensors_json(&raw);
        let mut m = media.filter(|m| !m.title.is_empty())?;
        let art_id = Self::parse_artwork_id(&raw);
        let helper = &self.helper;
        m.artwork = self
            .art
            .resolve(&art_id, || Self::query_artwork(&Self::helper_path(helper)));
        Some(m)
    }
}

impl OsSensorBridge for MacOsBridge {
    fn sample_hardware(&mut self) -> HardwareMetrics {
        if let Some(raw) = self.query_macos_sensors_helper() {
            let (_, _, _, hw) = Self::parse_macos_sensors_json(&raw);
            if let Some(mut h) = hw {
                let mut resolved_cpu: Option<f32> = None;
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(arr) = v
                        .get("hardware")
                        .and_then(|x| x.get("cpuTicks"))
                        .and_then(|x| x.as_array())
                    {
                        if arr.len() >= 4 {
                            if let (Some(u), Some(s), Some(i), Some(n)) = (
                                arr[0].as_u64(),
                                arr[1].as_u64(),
                                arr[2].as_u64(),
                                arr[3].as_u64(),
                            ) {
                                let cur = [u, s, i, n];
                                if let Some(prev) = self.prev_cpu_ticks {
                                    // All four counters must move forward before a delta is computed.
                                    if cur[0] >= prev[0]
                                        && cur[1] >= prev[1]
                                        && cur[2] >= prev[2]
                                        && cur[3] >= prev[3]
                                    {
                                        let du = cur[0] - prev[0];
                                        let ds = cur[1] - prev[1];
                                        let di = cur[2] - prev[2];
                                        let dn = cur[3] - prev[3];
                                        let tot = du + ds + di + dn;
                                        if tot > 0 {
                                            resolved_cpu = Some(
                                                (((du + ds + dn) as f64 * 100.0) / (tot as f64))
                                                    .clamp(0.0, 100.0)
                                                    as f32,
                                            );
                                        }
                                        self.prev_cpu_ticks = Some(cur);
                                    } else {
                                        // A counter went backwards (a reset, even of one counter): re-anchor without a delta.
                                        self.prev_cpu_ticks = Some(cur);
                                    }
                                } else {
                                    self.prev_cpu_ticks = Some(cur);
                                    if let Some(c) = v
                                        .get("hardware")
                                        .and_then(|x| x.get("cpuPct"))
                                        .and_then(|x| x.as_f64())
                                    {
                                        resolved_cpu = Some(c as f32);
                                    }
                                }
                            }
                        }
                    } else if let Some(c) = v
                        .get("hardware")
                        .and_then(|x| x.get("cpuPct"))
                        .and_then(|x| x.as_f64())
                    {
                        resolved_cpu = Some(c as f32);
                    }
                }
                h.cpu_pct = resolved_cpu.unwrap_or(self.last_hw.cpu_pct);
                self.last_hw = h;
                return self.last_hw.clone();
            }
        }
        let total_bytes = output_with_timeout(
            Command::new("sysctl").args(["-n", "hw.memsize"]),
            PROBE_TIMEOUT,
        )
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(16 * 1024 * 1024 * 1024);

        if let Some(vm) = output_with_timeout(&mut Command::new("vm_stat"), PROBE_TIMEOUT) {
            let txt = String::from_utf8_lossy(&vm.stdout);
            let (used, tot) = Self::parse_vm_stat_gb(&txt, total_bytes);
            self.last_hw.mem_used_gb = used;
            self.last_hw.mem_total_gb = tot;
        }

        if let Some(top) =
            output_with_timeout(Command::new("ps").args(["-A", "-o", "%cpu"]), PROBE_TIMEOUT)
        {
            let txt = String::from_utf8_lossy(&top.stdout);
            let sum: f32 = txt
                .lines()
                .skip(1)
                .filter_map(|l| l.trim().parse::<f32>().ok())
                .sum();
            let cpus = std::thread::available_parallelism()
                .map(|n| n.get() as f32)
                .unwrap_or(8.0);
            self.last_hw.cpu_pct = (sum / cpus).clamp(0.0, 100.0);
        }
        self.last_hw.clone()
    }

    fn active_window(&mut self) -> Option<ActiveWindowInfo> {
        if let Some(raw) = self.query_macos_sensors_helper() {
            let (win, _, _, _) = Self::parse_macos_sensors_json(&raw);
            if win.is_some() {
                return win;
            }
        }
        let script = r#"tell application "System Events"
set fp to first application process whose frontmost is true
set bid to bundle identifier of fp
set pname to name of fp
return bid & tab & pname
end tell"#;
        let out = output_with_timeout(
            Command::new("osascript").args(["-e", script]),
            PROBE_TIMEOUT,
        )?;
        if !out.status.success() {
            return None;
        }
        Self::parse_frontmost_tsv(&String::from_utf8_lossy(&out.stdout))
    }

    fn active_language_code(&mut self) -> Option<u32> {
        // The input source the sensors helper reports. Without the helper the language is
        // unknown; it isn't guessed from the configured input sources.
        let raw = self.query_macos_sensors_helper()?;
        let (_, lang, _, _) = Self::parse_macos_sensors_json(&raw);
        lang
    }

    fn display_asleep(&mut self) -> bool {
        let Some(raw) = self.query_macos_sensors_helper() else {
            return false;
        };
        serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("displayAsleep").and_then(|x| x.as_bool()))
            .unwrap_or(false)
    }

    fn media_snapshot(&mut self) -> MediaSnapshot {
        // The system fallbacks are skipped when a helper was given explicitly (tests).
        let fallbacks = self.helper.is_none();
        let mut step = 0;
        let sources = std::iter::from_fn(|| {
            step += 1;
            match step {
                1 => Some(self.helper_media()),
                2 if fallbacks => Some(self.query_media_control()),
                3 if fallbacks => Some(self.query_player_scripts()),
                _ => None,
            }
        });
        Self::choose_media(sources)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_helpers_artwork_is_fetched_once_per_track_and_sent_with_it() {
        use base64::Engine as _;
        let dir = std::env::temp_dir().join(format!("keyglass-macos-art-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = base64::engine::general_purpose::STANDARD
            .encode(crate::bridges::artwork::test_png(600, 600));
        let fetches = dir.join("fetches");
        let helper = dir.join("keyglass-sensors");
        std::fs::write(
            &helper,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = --artwork ]; then\n\
                 echo x >> '{fetches}'\n\
                 echo '{{\"media\":{{\"artworkId\":\"a1\",\"artwork\":\"{png}\"}}}}'\n\
                 else\n\
                 echo '{{\"media\":{{\"status\":\"ok\",\"title\":\"Song\",\"playing\":true,\"duration\":200,\"elapsed\":4,\"artworkId\":\"a1\"}}}}'\n\
                 fi\n",
                fetches = fetches.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut bridge = MacOsBridge::with_helper(helper.to_str().unwrap());
        let first = bridge.media_snapshot();
        assert_eq!(first.title, "Song");
        let art = first.artwork.expect("artwork");
        bridge.cached_tick = CachedSensorTick::default();
        assert_eq!(bridge.media_snapshot().artwork, Some(art));
        let fetched = std::fs::read_to_string(&fetches).unwrap();
        assert_eq!(fetched.lines().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn track(title: &str, playing: bool) -> MediaSnapshot {
        MediaSnapshot {
            title: title.into(),
            playing,
            ..MediaSnapshot::default()
        }
    }

    #[test]
    fn a_playing_fallback_beats_a_paused_or_empty_helper() {
        // macOS 15.4+: MediaRemote reports nothing, Music says it is playing.
        let got = MacOsBridge::choose_media([None, None, Some(track("Song", true))].into_iter());
        assert_eq!(got.title, "Song");
        assert!(got.playing);

        // The helper names a stale paused track; a fallback sees the one actually playing.
        let got = MacOsBridge::choose_media(
            [Some(track("Old", false)), None, Some(track("New", true))].into_iter(),
        );
        assert_eq!(got.title, "New");

        // Nothing is playing anywhere: the first paused track is shown.
        let got = MacOsBridge::choose_media(
            [None, Some(track("A", false)), Some(track("B", false))].into_iter(),
        );
        assert_eq!((got.title.as_str(), got.playing), ("A", false));

        // Nothing at all.
        assert_eq!(
            MacOsBridge::choose_media([None, None, None].into_iter()),
            MediaSnapshot::default()
        );
    }

    #[test]
    fn a_playing_helper_track_skips_the_fallbacks() {
        let mut asked = 0;
        let mut step = 0;
        let sources = std::iter::from_fn(|| {
            step += 1;
            match step {
                1 => Some(Some(track("Song", true))),
                2 | 3 => {
                    asked += 1;
                    Some(None)
                }
                _ => None,
            }
        });
        assert_eq!(MacOsBridge::choose_media(sources).title, "Song");
        assert_eq!(asked, 0);
    }

    #[test]
    fn parses_the_player_script_output() {
        let us = '\u{1f}';
        let line = format!("playing{us}Song{us}Artist{us}Album{us}245000{us}61500\n");
        let t = MacOsBridge::parse_player_script_output(&line).unwrap();
        assert_eq!((t.track_id.as_str(), t.art_url.as_str()), ("", ""));
        let m = t.snap;
        assert_eq!(m.title, "Song");
        assert_eq!(m.artists, "Artist");
        assert_eq!(m.album, "Album");
        assert_eq!(m.length_s, 245);
        assert_eq!(m.played_s, 62);
        assert!(m.playing);

        let paused = format!("paused{us}Song{us}{us}{us}1000{us}5000");
        let m = MacOsBridge::parse_player_script_output(&paused)
            .unwrap()
            .snap;
        assert!(!m.playing);
        assert_eq!(m.played_s, 1, "position is clamped to the track length");

        // Music names the track by its persistent id; Spotify adds an artwork URL.
        let music = format!("playing{us}Song{us}A{us}B{us}1000{us}0{us}8F2A01C3D4E5F607{us}\n");
        let t = MacOsBridge::parse_player_script_output(&music).unwrap();
        assert_eq!(t.track_id, "8F2A01C3D4E5F607");
        assert_eq!(t.art_url, "");
        assert_eq!(
            MacOsBridge::script_art_key(Player::Music, &t),
            "music:8F2A01C3D4E5F607"
        );
        let spotify = format!(
            "playing{us}Song{us}A{us}B{us}1000{us}0{us}spotify:track:abc{us}https://i.scdn.co/image/x"
        );
        let t = MacOsBridge::parse_player_script_output(&spotify).unwrap();
        assert_eq!(t.art_url, "https://i.scdn.co/image/x");
        assert_eq!(
            MacOsBridge::script_art_key(Player::Spotify, &t),
            "spotify:spotify:track:abc"
        );
        // Without an id the track's fields name it, so a new track still gets new art.
        let t = MacOsBridge::parse_player_script_output(&paused).unwrap();
        assert_eq!(
            MacOsBridge::script_art_key(Player::Music, &t),
            "music:Song||"
        );

        // Only https artwork is downloaded.
        assert_eq!(
            MacOsBridge::download_artwork("http://example.com/a.jpg"),
            None
        );
        assert_eq!(MacOsBridge::download_artwork("file:///etc/passwd"), None);

        assert_eq!(MacOsBridge::parse_player_script_output(""), None);
        assert_eq!(MacOsBridge::parse_player_script_output("\n"), None);
        let untitled = format!("playing{us}{us}A{us}B{us}1{us}1");
        assert_eq!(MacOsBridge::parse_player_script_output(&untitled), None);
    }

    #[test]
    fn parses_macos_vm_stat_frontmost_and_hitoolbox_source() {
        let sample = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                               10000.
Pages active:                            262144.
Pages inactive:                          100000.
Pages wired down:                        131072.
Pages occupied by compressor:            131072.";
        let (used, tot) = MacOsBridge::parse_vm_stat_gb(sample, 32 * 1024 * 1024 * 1024);
        assert!((tot - 32.0).abs() < 0.01);
        assert!((used - 8.0).abs() < 0.1);

        let w = MacOsBridge::parse_frontmost_tsv("com.microsoft.VSCode\tCode\tmain.rs\n").unwrap();
        assert_eq!(w.app_id, "com.microsoft.VSCode");

        // The schema keyglass_sensors.swift prints.
        let sensor_json = r#"{
            "frontmostApp":{"bundleId":"com.microsoft.VSCode","name":"Code","pid":1234},
            "hardware":{"batteryPct":88,"cpuPct":14.2,"gpuPct":31.5,"memTotalMB":32768,"memUsedMB":16384,"netRxBps":2097152,"netTxBps":65536},
            "inputSource":{"id":"com.apple.inputmethod.Kotoeri.KanaTyping.Japanese","language":"ja"},
            "media":{"album":"Alb","artist":"Art","duration":200.0,"elapsed":45.0,"playing":true,"status":"ok","title":"Song"}
        }"#;
        let (sw, sl, sm, shw) = MacOsBridge::parse_macos_sensors_json(sensor_json);
        assert_eq!(sw.unwrap().app_id, "com.microsoft.VSCode");
        assert_eq!(sl, Some(226));
        assert_eq!(sm.unwrap().title, "Song");
        let hw = shw.unwrap();
        assert!((hw.cpu_pct - 14.2).abs() < 0.01);
        assert!((hw.gpu_pct - 31.5).abs() < 0.01);
        assert_eq!(hw.net_down, "2.0 MB/s");
        assert_eq!(hw.net_up, "64 KB/s");

        // The track's artwork is named in every sample and fetched by id.
        let with_art =
            r#"{"media":{"status":"ok","title":"Song","playing":true,"artworkId":"9f3a-1200"}}"#;
        assert_eq!(MacOsBridge::parse_artwork_id(with_art), "9f3a-1200");
        assert_eq!(MacOsBridge::parse_artwork_id(sensor_json), "");
        assert_eq!(
            MacOsBridge::parse_artwork(r#"{"media":{"artworkId":"x","artwork":"AAEC"}}"#),
            Some(vec![0, 1, 2])
        );
        assert_eq!(
            MacOsBridge::parse_artwork(r#"{"media":{"artworkId":""}}"#),
            None
        );

        let unknown_tis = r#"{"inputSource":{"id":"com.custom.MyUnknownIME"}}"#;
        let (_, ul, _, _) = MacOsBridge::parse_macos_sensors_json(unknown_tis);
        assert_eq!(ul, None);

        // CPU usage comes from how far the cpuTicks counters moved since the previous poll.
        let mut br = MacOsBridge::new();
        let make_tick = |u: u64, s: u64, i: u64, n: u64| {
            format!(
                r#"{{"hardware":{{"cpuTicks":[{u},{s},{i},{n}],"gpuPct":0,"memTotalMB":16384,"memUsedMB":4096,"netRxBps":0,"netTxBps":0}}}}"#
            )
        };
        let apply_tick = |b: &mut MacOsBridge, raw: String| {
            b.cached_tick = CachedSensorTick {
                at: Some(Instant::now()),
                raw: Some(raw),
            };
            b.sample_hardware().cpu_pct
        };
        assert_eq!(apply_tick(&mut br, make_tick(100, 50, 850, 0)), 0.0);
        // A quarter of the ticks were busy: 25 %.
        assert!((apply_tick(&mut br, make_tick(125, 50, 925, 0)) - 25.0).abs() < 0.1);
        // Ticks that didn't move keep the last reading (25 %).
        assert!((apply_tick(&mut br, make_tick(125, 50, 925, 0)) - 25.0).abs() < 0.1);
        // A sample without cpuTicks keeps the last reading.
        let missing_cpu = r#"{"hardware":{"gpuPct":0,"memTotalMB":16384,"memUsedMB":4096,"netRxBps":0,"netTxBps":0}}"#.to_string();
        assert!((apply_tick(&mut br, missing_cpu) - 25.0).abs() < 0.1);
        // A malformed counter ("bad" or null) keeps the last reading and the previous baseline.
        let malformed = r#"{"hardware":{"cpuTicks":[130,null,"bad",0],"gpuPct":0,"memTotalMB":16384,"memUsedMB":4096,"netRxBps":0,"netTxBps":0}}"#.to_string();
        assert!((apply_tick(&mut br, malformed) - 25.0).abs() < 0.1);
        assert_eq!(br.prev_cpu_ticks, Some([125, 50, 925, 0]));
        // A counter that went backwards (user 125 to 10) starts a new baseline instead of a bogus
        // reading.
        assert!((apply_tick(&mut br, make_tick(10, 50, 1000, 0)) - 25.0).abs() < 0.1);
        // From the new baseline only idle ticks advance: 0 %.
        assert_eq!(apply_tick(&mut br, make_tick(10, 50, 1100, 0)), 0.0);
    }
}
