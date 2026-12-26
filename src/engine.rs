//! Decides what plays where and when: starts, pauses and releases the players.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::HWND;
use windows::Win32::Media::MediaFoundation::MF_E_NOT_FOUND;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, GetCurrentProcess, SetProcessWorkingSetSize,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HRESULT, Result, w};

use crate::audio::Audio;
use crate::desktop::{self, Monitor, Rect};
use crate::frames::Frames;
use crate::library::{self, Selection};
use crate::player::{Player, Stage};
use crate::settings::{Fit, Settings};
use crate::video;

/// How often to check whether windows cover the desktop. Events report most changes at once.
const COVER_CHECK: Duration = Duration::from_secs(1);
/// How long the GPU stays in use after being covered, so quick window switching does not flicker.
const RELEASE_AFTER: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(3);
const CONVERTER_CHECK: Duration = Duration::from_millis(250);

// The window procedure and hooks only set these flags; the work happens in `Engine::tick`.
pub static CHECK_COVER: AtomicBool = AtomicBool::new(true);
pub static REBUILD: AtomicBool = AtomicBool::new(false);
pub static RELOAD: AtomicBool = AtomicBool::new(false);
pub static LOCKED: AtomicBool = AtomicBool::new(false);
pub static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);
pub static SAVER: AtomicBool = AtomicBool::new(false);

/// The state as it travels between the processes: one bit each.
#[derive(Clone, Copy)]
pub enum Flag {
    Selected,
    GpuInUse,
    Playing,
    Paused,
    Covered,
    Locked,
    DisplayOff,
    EnergySaver,
    Preparing,
    Failed,
    OnBattery,
    Fullscreen,
    /// Always set, so an answer is never 0.
    Running,
}

impl Flag {
    pub fn is_in(self, status: isize) -> bool {
        status >> self as isize & 1 == 1
    }
}

/// One wallpaper and the monitors it is on.
struct Channel {
    source: PathBuf,
    /// Where it belongs. Empty: it only keeps playing until the next one is prepared.
    monitors: Vec<usize>,
    /// Where its pictures are on screen.
    showing: Vec<usize>,
    player: Option<Player>,
    /// Frame number to continue from after the GPU was released.
    position: u32,
    running: bool,
    hidden_since: Option<Instant>,
    retry_at: Option<Instant>,
    /// Failed attempts in a row.
    failures: u32,
    /// The child process and the file it writes.
    converter: Option<(Child, PathBuf)>,
    /// The file is known to be there, so nobody has to look again while the wallpaper is hidden.
    prepared: bool,
}

impl Channel {
    fn new(source: PathBuf) -> Self {
        Self {
            source,
            monitors: Vec::new(),
            showing: Vec::new(),
            player: None,
            position: 0,
            running: false,
            hidden_since: None,
            retry_at: None,
            failures: 0,
            converter: None,
            prepared: false,
        }
    }

    fn stop_converter(&mut self) {
        if let Some((child, dest)) = self.converter.take() {
            library::cancel_conversion(child, &dest);
        }
    }

    /// The prepared file, or `None` while a child process is still writing it.
    fn prepare(&mut self, areas: &[Rect], max_fps: u32) -> Result<Option<PathBuf>> {
        let file = video::cached_path(&self.source, areas, max_fps).ok_or(MF_E_NOT_FOUND)?;
        if let Some((child, _)) = &mut self.converter {
            let Some(status) = child.try_wait()? else {
                return Ok(None);
            };
            self.converter = None;
            if !status.success() {
                return Err(HRESULT(status.code().unwrap_or(-1)).into());
            }
        }
        if Frames::open(&file).is_err() {
            let child = spawn_converter(&self.source, &file, areas, max_fps)?;
            self.converter = Some((child, file));
            return Ok(None);
        }
        Ok(Some(file))
    }

    /// Releases the decoder, textures and GPU device. The last picture stays on screen.
    fn release(&mut self) {
        if let Some(player) = self.player.take() {
            self.position = player.position();
        }
        self.running = false;
        trim_memory();
    }

    /// On screen wherever it belongs, and with a player.
    fn is_ready(&self) -> bool {
        self.player.is_some() && self.monitors.iter().all(|m| self.showing.contains(m))
    }

    /// The last picture is on screen, even if there is no player right now.
    fn is_shown(&self) -> bool {
        self.monitors.iter().all(|m| self.showing.contains(m))
    }
}

pub struct Engine {
    // The stage draws into the window, so it goes first.
    stage: Option<Stage>,
    wall: Option<HWND>,
    backdrop: Option<HWND>,
    monitors: Vec<Monitor>,
    channels: Vec<Channel>,
    selection: Selection,
    settings: Settings,
    audio: Option<(PathBuf, Audio)>,
    audio_playing: bool,
    /// The time for the next wallpaper has to be calculated again.
    pub reschedule: bool,
    /// There is another selection, which the window does not know yet.
    pub news: bool,
    pub user_paused: bool,
    covered: Vec<bool>,
    fullscreen: bool,
    on_battery: bool,
    next_check: Instant,
    /// Trims memory once, when everything is running after a start.
    trim_at: Option<Instant>,
}

impl Engine {
    pub fn new(paused: bool) -> Self {
        let mut engine = Self {
            stage: None,
            wall: None,
            backdrop: None,
            monitors: desktop::monitors(),
            channels: Vec::new(),
            selection: Selection::load(),
            settings: Settings::load(),
            audio: None,
            audio_playing: false,
            reschedule: true,
            news: false,
            user_paused: paused,
            covered: Vec::new(),
            fullscreen: false,
            on_battery: on_battery(),
            next_check: Instant::now(),
            trim_at: None,
        };
        engine.assign();
        engine
    }

    /// Reads selection and settings again after another process has changed them.
    fn load(&mut self) {
        let selection = Selection::load();
        let settings = Settings::load();
        if selection != self.selection {
            self.selection = selection;
            self.news = true;
            // Whoever picks a wallpaper wants to see it.
            self.user_paused = false;
            for channel in &mut self.channels {
                channel.retry_at = None;
                channel.failures = 0;
            }
        }
        let old = std::mem::replace(&mut self.settings, settings);
        if old.fit != self.settings.fit
            && let Some(stage) = &mut self.stage
        {
            let _ = stage.set_fit(self.settings.fit);
            self.update_backdrop();
        }
        if old.max_fps != self.settings.max_fps {
            // Every video has to be prepared again; the old version plays until then.
            for channel in &mut self.channels {
                channel.stop_converter();
                channel.monitors.clear();
            }
        }
        match &self.audio {
            Some(_) if self.settings.volume == 0 => {
                self.audio = None;
                self.trim_at = Some(Instant::now() + Duration::from_secs(1));
            }
            Some((_, audio)) => audio.set_volume(self.settings.volume),
            None => {}
        }
        self.assign();
        self.reschedule = true;
        CHECK_COVER.store(true, Relaxed);
    }

    /// Distributes the selected wallpapers among the monitors.
    fn assign(&mut self) {
        let mut wanted: Vec<(PathBuf, Vec<usize>)> = Vec::new();
        for (i, monitor) in self.monitors.iter().enumerate() {
            let path = self.selection.for_monitor(&monitor.id);
            // A video that is gone right now may come back, for example on an external disk.
            let video = path.map(|p| library::resolve(p).map_or(p.to_owned(), |w| w.video));
            match video {
                Some(video) => match wanted.iter_mut().find(|w| w.0 == video) {
                    Some((_, monitors)) => monitors.push(i),
                    None => wanted.push((video, vec![i])),
                },
                None => {
                    if let Some(stage) = &mut self.stage {
                        stage.clear(&[i]);
                    }
                    for channel in &mut self.channels {
                        channel.showing.retain(|&m| m != i);
                    }
                }
            }
        }
        // After a change of the frame rate, a retired channel may have the same source.
        let retired = |c: &Channel| c.monitors.is_empty();
        let mut channels = std::mem::take(&mut self.channels);
        let mut new = Vec::new();
        for (video, monitors) in wanted {
            let known = channels
                .iter()
                .position(|c| c.source == video && !retired(c));
            let mut channel = match known {
                Some(i) => channels.remove(i),
                None => Channel::new(video),
            };
            channel.monitors = monitors;
            new.push(channel);
        }
        for mut old in channels {
            // Keeps playing until its successor is prepared.
            old.stop_converter();
            old.monitors.clear();
            if !old.showing.is_empty() {
                new.push(old);
            }
        }
        self.channels = new;
    }

    pub fn status(&self) -> isize {
        let any = |f: fn(&Channel) -> bool| self.channels.iter().any(f);
        let flags = [
            (Flag::Selected, any(|c| !c.monitors.is_empty())),
            (Flag::GpuInUse, any(|c| c.player.is_some())),
            (Flag::Playing, any(|c| c.running)),
            (Flag::Paused, self.user_paused),
            (
                Flag::Covered,
                !self.covered.is_empty() && self.covered.iter().all(|&c| c),
            ),
            (Flag::Locked, LOCKED.load(Relaxed)),
            (Flag::DisplayOff, DISPLAY_OFF.load(Relaxed)),
            (Flag::EnergySaver, SAVER.load(Relaxed)),
            (Flag::Preparing, any(|c| c.converter.is_some())),
            (Flag::Failed, any(|c| c.failures > 0)),
            (
                Flag::OnBattery,
                self.settings.pause_on_battery && self.on_battery,
            ),
            (
                Flag::Fullscreen,
                self.settings.pause_on_fullscreen && self.fullscreen,
            ),
            (Flag::Running, true),
        ];
        let bits = flags.iter().map(|&(f, on)| isize::from(on) << f as isize);
        bits.sum()
    }

    pub fn power_changed(&mut self) {
        self.on_battery = on_battery();
    }

    /// When the next wallpaper is due. `None`: never.
    pub fn shuffle_in(&self) -> Option<Duration> {
        let minutes = self.settings.shuffle;
        let changed = Selection::changed()?;
        let age = SystemTime::now()
            .duration_since(changed)
            .unwrap_or_default();
        let every = Duration::from_secs(u64::from(minutes) * 60);
        (minutes > 0).then(|| every.saturating_sub(age))
    }

    /// Picks another wallpaper from the library.
    pub fn shuffle(&mut self) {
        let library = library::scan(&self.settings);
        let shown: Vec<_> = self
            .channels
            .iter()
            .filter(|c| !c.monitors.is_empty())
            .map(|c| library::normalized(&c.source))
            .collect();
        let favorites = &self.settings.favorites;
        let all = library.wallpapers.iter().map(|w| (w.key(), &w.video));
        let mut choice: Vec<_> = all.clone().collect();
        // With fewer than two favorites there would be no change at all.
        if self.settings.shuffle_favorites && favorites.len() > 1 {
            choice.retain(|(key, _)| favorites.contains(key));
        }
        let keys: Vec<_> = choice.iter().map(|(key, _)| key.as_str()).collect();
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let mut random = now.unwrap_or_default().subsec_nanos() as usize / 100;
        let mut used = Vec::new();
        // Every display with a wallpaper of its own gets another one of its own.
        let single = self.selection.single.iter_mut().map(|(_, path)| path);
        let everywhere = self.selection.everywhere.get_or_insert_default();
        for path in single.chain([everywhere]) {
            let current = library::resolve(path).map_or(library::normalized(path), |w| w.key());
            // Counts as changed even if there is nothing else, so it is not tried again at once.
            if let Some(i) = pick(&keys, &shown, &current, &used, random) {
                *path = choice[i].1.clone();
                used.push(i);
            }
            random = random / 7 + 13;
        }
        if self
            .selection
            .everywhere
            .as_ref()
            .is_some_and(|p| p.as_os_str().is_empty())
        {
            self.selection.everywhere = None;
        }
        self.news = true;
        let _ = self.selection.save();
        self.assign();
        self.reschedule = true;
    }

    /// Starts over with window and monitors; the players start on the next `tick`.
    fn rebuild(&mut self) {
        self.audio = None;
        for channel in &mut self.channels {
            channel.release();
            channel.showing.clear();
        }
        self.channels.retain(|c| !c.monitors.is_empty());
        self.stage = None;
        for window in [self.wall.take(), self.backdrop.take()]
            .into_iter()
            .flatten()
        {
            // SAFETY: our own window; if Explorer already destroyed it, the call merely fails.
            unsafe {
                let _ = DestroyWindow(window);
            }
        }
        self.monitors = desktop::monitors();
        self.assign();
        CHECK_COVER.store(true, Relaxed);
    }

    /// Before the program ends.
    pub fn stop(&mut self) {
        for channel in &mut self.channels {
            channel.stop_converter();
        }
        self.rebuild();
    }

    /// Explorer restarting, driver update, missing file: try again later, less and less often.
    fn fail(&mut self, index: usize, what: &str, error: &windows::core::Error) -> Instant {
        log_error(what, error);
        let channel = &mut self.channels[index];
        // 3 s, 6 s, 12 s ... up to about 13 minutes: an unreadable video must not keep the GPU busy.
        let at = Instant::now() + RETRY * (1 << channel.failures.min(8));
        channel.retry_at = Some(at);
        channel.failures += 1;
        channel.release();
        // The wallpaper layer is gone, or was never there: only a new one helps.
        // SAFETY: query only.
        let alive = |w: HWND| unsafe { IsWindow(Some(w)) }.as_bool();
        if !self.wall.is_some_and(alive) || self.stage.is_none() {
            self.rebuild();
        }
        at
    }

    /// Does whatever is due and says when to continue. `None`: not before the next event.
    pub fn tick(&mut self) -> Option<Instant> {
        if RELOAD.swap(false, Relaxed) {
            self.load();
        }
        if REBUILD.swap(false, Relaxed) {
            self.rebuild();
            // The situation has changed, so do not wait out an earlier failure.
            for channel in &mut self.channels {
                channel.retry_at = None;
                channel.failures = 0;
            }
        }
        if self.channels.is_empty() {
            self.update_audio();
            return None;
        }

        let now = Instant::now();
        let dark = LOCKED.load(Relaxed) || DISPLAY_OFF.load(Relaxed) || SAVER.load(Relaxed);
        let off = dark || (self.settings.pause_on_battery && self.on_battery);
        if !off && (CHECK_COVER.swap(false, Relaxed) || now >= self.next_check) {
            self.covered = desktop::covered(&self.monitors);
            self.fullscreen =
                self.settings.pause_on_fullscreen && desktop::fullscreen_app(&self.monitors);
            self.next_check = now + COVER_CHECK;
        }
        let mut wake: Option<Instant> = None;
        let mut at = |time: Option<Instant>| wake = [wake, time].into_iter().flatten().min();
        let mut i = 0;
        while i < self.channels.len() {
            at(self.tick_channel(i, now, off));
            i += 1;
        }
        // Everything they showed is covered by their successors.
        self.channels
            .retain(|c| !c.monitors.is_empty() || !c.showing.is_empty());
        self.update_audio();
        at(self.stage.as_mut().and_then(Stage::settle));
        if let Some(due) = self.trim_at {
            if now >= due {
                self.trim_at = None;
                trim_memory();
            } else {
                at(Some(due));
            }
        }
        wake
    }

    fn is_covered(&self, channel: &Channel) -> bool {
        let mut on = channel.monitors.iter().chain(&channel.showing);
        on.all(|&i| self.covered.get(i).copied().unwrap_or(false))
    }

    fn tick_channel(&mut self, index: usize, now: Instant, off: bool) -> Option<Instant> {
        let channel = &self.channels[index];
        if off || self.fullscreen {
            return self.hidden(index, now, off);
        }
        if self.is_covered(channel) {
            let hidden = self.hidden(index, now, false);
            let ready = self.prepare_hidden(index, now);
            return [hidden, ready].into_iter().flatten().min();
        }
        if self.user_paused && channel.is_shown() {
            return self.hidden(index, now, true);
        }
        let mut wake = None;
        let channel = &mut self.channels[index];
        channel.hidden_since = None;
        if !channel.is_ready() {
            if let Some(at) = channel.retry_at.filter(|&at| now < at) {
                wake = Some(at);
            } else {
                match self.start(index) {
                    Ok(true) => {
                        let channel = &mut self.channels[index];
                        channel.retry_at = None;
                        channel.failures = 0;
                    }
                    Ok(false) => {
                        wake = Some(now + CONVERTER_CHECK);
                        self.channels[index].retry_at = wake;
                    }
                    Err(e) => return Some(self.fail(index, "Start", &e)),
                }
            }
        }
        if self.user_paused {
            return wake.or_else(|| self.hidden(index, now, true));
        }
        let channel = &mut self.channels[index];
        let Some(player) = channel.player.as_mut() else {
            return wake;
        };
        if !channel.running {
            channel.running = true;
            player.resume();
        }
        if player.wait().is_zero()
            && let Err(e) = player.advance()
        {
            return Some(self.fail(index, "Playback", &e));
        }
        let due = Instant::now() + player.wait();
        Some(wake.map_or(due, |w| w.min(due)))
    }

    /// Nobody can see it, or it is paused: stop at once, release the GPU a little later.
    /// `off`: there is no need to check whether it is still covered.
    fn hidden(&mut self, index: usize, now: Instant, off: bool) -> Option<Instant> {
        // When the display is off, Windows reports it turning back on.
        let poll = (!off).then_some(self.next_check);
        let channel = &mut self.channels[index];
        channel.running = false;
        let release_at = *channel.hidden_since.get_or_insert(now) + RELEASE_AFTER;
        if channel.player.is_none() {
            return poll;
        }
        if now >= release_at {
            channel.release();
            return poll;
        }
        Some(poll.map_or(release_at, |p| p.min(release_at)))
    }

    /// Prepares a new wallpaper behind a window, so it is there at once when the window closes.
    fn prepare_hidden(&mut self, index: usize, now: Instant) -> Option<Instant> {
        let areas: Vec<_> = self.monitors.iter().map(|m| m.bounds).collect();
        let channel = &mut self.channels[index];
        if channel.prepared || channel.player.is_some() || channel.monitors.is_empty() {
            return None;
        }
        if let Some(at) = channel.retry_at.filter(|&at| now < at) {
            return Some(at);
        }
        match channel.prepare(&areas, self.settings.max_fps) {
            Ok(Some(_)) => {
                channel.prepared = true;
                channel.retry_at = None;
                channel.failures = 0;
                None
            }
            Ok(None) => {
                channel.retry_at = Some(now + CONVERTER_CHECK);
                channel.retry_at
            }
            Err(e) => Some(self.fail(index, "Start", &e)),
        }
    }

    /// Starts the wallpaper of a channel. `false`: it is still being prepared.
    fn start(&mut self, index: usize) -> Result<bool> {
        let areas: Vec<_> = self.monitors.iter().map(|m| m.bounds).collect();
        let channel = &mut self.channels[index];
        let max_fps = self.settings.max_fps;
        if channel.player.is_none() {
            let Some(file) = channel.prepare(&areas, max_fps)? else {
                return Ok(false);
            };
            // The cache drops what has not been used for the longest time.
            if let Ok(used) = std::fs::File::options().append(true).open(&file) {
                let _ = used.set_modified(SystemTime::now());
            }
            let mut player = Player::new(&file, channel.position)?;
            // The new pictures replace the old ones only when they are ready.
            player.advance()?;
            channel.player = Some(player);
            channel.running = true;
        }

        self.open_stage()?;
        let (Some(stage), Some(wall)) = (&mut self.stage, self.wall) else {
            return Ok(false);
        };
        let channel = &mut self.channels[index];
        if let Some(player) = &channel.player {
            let known = |m: &&usize| channel.showing.contains(m);
            // The same wallpaper continues without a transition.
            let same: Vec<_> = channel.monitors.iter().filter(known).copied().collect();
            let new = channel.monitors.iter().filter(|m| !known(m));
            let new: Vec<_> = new.copied().collect();
            let shown = stage
                .show(player, &same, false)
                .and_then(|()| stage.show(player, &new, true));
            if shown.is_err() {
                // `fail` then starts over with a new window.
                self.stage = None;
                return shown.map(|()| false);
            }
        }
        channel.showing = channel.monitors.clone();
        let taken = channel.showing.clone();
        for (i, other) in self.channels.iter_mut().enumerate() {
            if i != index {
                other.showing.retain(|m| !taken.contains(m));
            }
        }
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(wall, SW_SHOWNOACTIVATE);
        }
        self.trim_at = Some(Instant::now() + Duration::from_secs(3));
        Ok(true)
    }

    /// Creates the window behind the icons, if it does not exist (any more).
    fn open_stage(&mut self) -> Result<()> {
        // SAFETY: query only.
        let exists = |&w: &HWND| unsafe { IsWindow(Some(w)) }.as_bool();
        let wall = match self.wall.filter(exists) {
            Some(wall) => wall,
            None => {
                let style = WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TRANSPARENT;
                self.stage = None;
                let wall = crate::create_window(w!("frame-lite-wallpaper"), style)?;
                self.wall = Some(wall);
                desktop::embed(wall, desktop::bounding(&self.monitors))?;
                wall
            }
        };
        if self.stage.is_none() {
            self.stage = Some(Stage::new(wall, &self.monitors, self.settings.fit)?);
        }
        self.update_backdrop();
        Ok(())
    }

    /// Black bars beside a picture that is shown whole, instead of whatever is behind it.
    fn update_backdrop(&mut self) {
        // SAFETY: query only.
        let exists = |&w: &HWND| unsafe { IsWindow(Some(w)) }.as_bool();
        let Some(wall) = self.wall.filter(exists) else {
            return;
        };
        let bars = self.settings.fit == Fit::Whole;
        match self.backdrop.filter(exists) {
            None if bars => self.backdrop = desktop::backdrop(wall).ok(),
            Some(window) if !bars => {
                // SAFETY: our own window.
                unsafe {
                    let _ = DestroyWindow(window);
                }
                self.backdrop = None;
            }
            _ => {}
        }
    }

    /// The sound belongs to the first wallpaper that is playing.
    fn update_audio(&mut self) {
        let playing = self.channels.iter().find(|c| c.running && c.is_ready());
        let Some(channel) = playing.filter(|_| self.settings.volume > 0) else {
            // While the player exists, playback may continue at any moment.
            let released = self.channels.iter().all(|c| c.player.is_none());
            if released {
                self.audio = None;
            } else if let Some((_, audio)) = &self.audio
                && self.audio_playing
            {
                audio.pause();
            }
            self.audio_playing = false;
            return;
        };
        let same = |(source, _): &&(PathBuf, Audio)| *source == channel.source;
        if self.audio.as_ref().filter(same).is_none() {
            let new = Audio::new(&channel.source, self.settings.volume);
            self.audio = new.ok().map(|audio| (channel.source.clone(), audio));
            self.audio_playing = false;
        }
        if let Some((_, audio)) = &self.audio
            && !self.audio_playing
        {
            audio.play(channel.player.as_ref().map_or(0.0, Player::time));
            self.audio_playing = true;
        }
    }
}

fn on_battery() -> bool {
    let mut power = SYSTEM_POWER_STATUS::default();
    // SAFETY: `power` is writable. 0 means: not plugged in; PCs without a battery report 1.
    unsafe { GetSystemPowerStatus(&mut power) }.is_ok() && power.ACLineStatus == 0
}

pub fn spawn_converter(
    source: &Path,
    dest: &Path,
    monitors: &[Rect],
    max_fps: u32,
) -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .arg("--optimize")
        .args([source, dest])
        .arg(max_fps.to_string())
        .args(monitors.iter().map(|m| format!("{}x{}", m.w, m.h)))
        .creation_flags(CREATE_NO_WINDOW.0 | BELOW_NORMAL_PRIORITY_CLASS.0)
        .spawn()
}

/// Keeps only the last error; nothing is written during normal operation.
fn log_error(what: &str, error: &windows::core::Error) {
    let _ = std::fs::write(library::log_file(), format!("{what}: {error}\n"));
}

/// Chooses the next wallpaper for one display: preferably one that is nowhere on screen, otherwise one
/// that at least no other display gets now. `None`: there is nothing but the current one.
fn pick(
    all: &[&str],
    shown: &[String],
    current: &str,
    used: &[usize],
    random: usize,
) -> Option<usize> {
    let others: Vec<_> = (0..all.len()).filter(|&i| all[i] != current).collect();
    let unused = |i: &usize| !used.contains(i);
    let hidden = |i: &usize| !shown.iter().any(|s| s == all[*i]);
    let best: Vec<_> = others
        .iter()
        .copied()
        .filter(|i| unused(i) && hidden(i))
        .collect();
    let good: Vec<_> = others.iter().copied().filter(unused).collect();
    let from = [best, good, others].into_iter().find(|v| !v.is_empty())?;
    Some(from[random % from.len()])
}

/// Gives back pages that were only needed during startup.
pub fn trim_memory() {
    // SAFETY: affects only our own process.
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::pick;

    #[test]
    fn the_next_wallpaper_is_another_one() {
        let all = ["a", "b", "c"];
        let shown = ["a".to_owned(), "b".to_owned()];
        for random in 0..5 {
            assert_eq!(pick(&all, &shown, "a", &[], random), Some(2));
            // "c" is taken, so the two displays swap.
            assert_eq!(pick(&all, &shown, "a", &[2], random), Some(1));
            assert_ne!(pick(&all, &shown, "b", &[0, 1, 2], random), Some(1));
        }
        assert_eq!(pick(&["a"], &shown, "a", &[], 3), None);
        assert_eq!(pick(&[], &[], "", &[], 3), None);
    }
}
