//! The window: library, Workshop and settings, with an island at the top that shows what is going on.
//!
//! Runs in a process of its own that ends when the window is closed. It writes settings and
//! selection to their files and tells the player to read them again.

mod discover_page;
mod draw;
mod island;
mod library_page;
mod motion;
mod pictures;
mod popup;
mod settings_page;
mod sheet;
mod shell;
mod theme;
mod widgets;
mod workshop_page;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;

use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::desktop::{self, Monitor};
use crate::library::{self, Library, Selection, Wallpaper};
use crate::online;
use crate::settings::Settings;
use crate::steam::{self, News, Request, Trouble};
use crate::update::{self, Release};
use crate::{WM_RELOAD, control_window, menus, player_status, spawn_self, tell_player, tray};

use discover_page::Discover;
use draw::{Align, BOLD, Color, Font, Picture, Pixels, R, REGULAR, SEMIBOLD};
use island::{Island, Toast, Undo};
use motion::ease_out;
use pictures::{Clip, Live, Pictures, Source};
use sheet::Sheet;
use shell::{Kind, Later, Options, Scene, Teller, Ui, id};
use widgets::{Field, icon};
use workshop_page::Workshop;

pub use popup::{message, setup, uninstall};

/// The player's state has changed.
const WM_ENGINE: u32 = WM_APP + 41;
/// Come to the front; the first parameter says why, see `Start`.
const WM_SHOW: u32 = WM_APP + 42;
const CLASS: PCWSTR = w!("frame-lite-app");

/// Why the window is opened.
#[derive(Clone, Copy, PartialEq)]
pub enum Start {
    Library,
    /// Right after an update.
    Updated,
    /// Someone wants to look for updates.
    Updates,
}

pub enum Event {
    /// Pictures on the old graphics device are gone.
    NewCanvas,
    Active(bool),
    Monitors,
    Player,
    Show(usize),
    Dropped(Vec<PathBuf>),
    Picture(Source, Option<Pixels>),
    Clip(String, Clip),
    /// A new picture of the moving preview.
    Frame,
    Library(Library),
    /// Results of a search on the web, with its number and page.
    Found(u64, u32, Result<online::Found, String>),
    /// How far a download from the web is, 0 to 1.
    Progress(online::Video, f32),
    Downloaded(online::Video, Result<PathBuf, String>),
    /// yt-dlp and Deno are there, or why not.
    Tools(Result<(), String>),
    Cache(u64),
    Steam(News),
    /// The newest release, if it is newer than this one.
    Release(Result<Option<Release>, String>),
    UpdateFailed(String),
    /// The worker of a dialog is finished.
    Done(Result<(), String>),
}

/// Opens the window, or brings the open one to the front.
pub fn run(start: Start) {
    if let Some(open) = window() {
        // SAFETY: our own window in another process.
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = PostMessageW(Some(open), WM_SHOW, WPARAM(start as usize), LPARAM(0));
        }
        return;
    }
    if control_window().is_none() {
        spawn_self(&[]);
    }
    // SAFETY: once per process, before any other COM call. File dialogs need this kind.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let options = Options {
        class: CLASS,
        title: "FrameLite",
        size: (1180.0, 780.0),
        min_size: Some((880.0, 580.0)),
    };
    let scene = |teller| Box::new(App::new(teller, start)) as Box<dyn Scene>;
    if let Err(e) = shell::run(&options, scene) {
        popup::plain_message(&format!("The window could not be opened.\n{e}"));
    }
}

pub fn window() -> Option<HWND> {
    // SAFETY: query only.
    unsafe { FindWindowW(CLASS, None) }.ok()
}

/// Called by the player when its state has changed.
pub fn notify() {
    if let Some(window) = window() {
        // SAFETY: our own window in another process.
        unsafe {
            let _ = PostMessageW(Some(window), WM_ENGINE, WPARAM(0), LPARAM(0));
        }
    }
}

/// With the paths of the videos themselves; older versions saved the folder around them.
fn load_selection() -> Selection {
    let mut selection = Selection::load();
    let paths = selection.single.iter_mut().map(|(_, path)| path);
    for path in paths.chain(&mut selection.everywhere) {
        if let Some(wallpaper) = library::resolve(path) {
            *path = wallpaper.video;
        }
    }
    selection
}

fn open_link(link: &str) {
    // SAFETY: texts live through the call; `link` is always one of ours or a folder.
    unsafe {
        let link = HSTRING::from(link);
        ShellExecuteW(None, w!("open"), &link, None, None, SW_SHOWNORMAL);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Page {
    Library,
    Workshop,
    Discover,
    Settings,
}

const PAGES: [(Page, &str); 4] = [
    (Page::Library, "Library"),
    (Page::Workshop, "Workshop"),
    (Page::Discover, "Discover"),
    (Page::Settings, "Settings"),
];

#[derive(Clone, Copy, Default, PartialEq)]
enum Sort {
    #[default]
    Newest,
    Name,
    Size,
}

enum Update {
    Unknown,
    Checking,
    Current,
    Available(Release),
    Loading,
    Failed(String),
}

/// What should move under the mouse.
#[derive(Clone, PartialEq)]
enum Preview {
    Video(PathBuf),
    Gif(String),
}

enum Moving {
    Video(Live),
    Gif {
        frames: Clip,
        at: usize,
        next: f64,
    },
    /// Still being loaded.
    Waiting,
}

/// The one preview that moves.
struct Stage {
    what: Preview,
    since: f64,
    moving: Option<Moving>,
    /// The latest picture, and since when there has been one.
    picture: Option<(Picture, f64)>,
}

pub struct App {
    teller: Teller,
    settings: Settings,
    selection: Selection,
    monitors: Vec<Monitor>,
    library: Library,
    loaded: bool,
    status: isize,
    /// On the first monitor.
    current: Option<Wallpaper>,
    autostart: bool,
    cache: Option<u64>,
    update: Update,

    page: Page,
    /// When the page was opened; its contents arrive one after the other.
    since: f64,
    sort: Sort,
    favorites_only: bool,
    search: Field,
    /// The results are new, so start at the top.
    scroll_up: bool,
    island: Island,
    workshop: Workshop,
    discover: Discover,
    sheet: Option<Sheet>,

    pictures: Pictures,
    arrived: Vec<(Source, Option<Pixels>)>,
    preview: Option<Stage>,
    wanted: Option<Preview>,

    steam: Option<Sender<Request>>,
    /// Workshop number and how far, 0 to 1.
    downloads: HashMap<u64, f32>,

    later: Vec<Later>,
    /// Settings are written at this time, so dragging a slider does not write hundreds of files.
    save_at: Option<f64>,
    /// Of the settings page, measured while drawing it.
    settings_height: f32,
    now: f64,
    scanned: f64,
    /// Look for updates with the next frame.
    check_updates: bool,
}

impl App {
    fn new(teller: Teller, start: Start) -> Self {
        let mut settings = Settings::load();
        let waiting = settings.removed.len();
        settings
            .removed
            .retain(|&id| library::workshop_folder(id).is_some());
        if settings.removed.len() != waiting {
            let _ = settings.save();
        }
        menus::color(settings.dark);
        let mut app = Self {
            pictures: Pictures::new(teller.clone()),
            teller,
            settings,
            selection: load_selection(),
            monitors: desktop::monitors(),
            library: Library {
                wallpapers: Vec::new(),
                unsupported: 0,
            },
            loaded: false,
            status: player_status(),
            current: None,
            autostart: tray::autostart(),
            cache: None,
            update: Update::Unknown,
            page: Page::Library,
            since: 0.0,
            sort: Sort::default(),
            favorites_only: false,
            search: Field::default(),
            scroll_up: false,
            island: Island::default(),
            workshop: Workshop::default(),
            discover: Discover::default(),
            sheet: None,
            arrived: Vec::new(),
            preview: None,
            wanted: None,
            steam: None,
            downloads: HashMap::new(),
            later: Vec::new(),
            save_at: None,
            settings_height: 0.0,
            now: 0.0,
            scanned: 0.0,
            check_updates: false,
        };
        app.selection_changed();
        app.scan();
        app.started(start);
        app
    }

    fn started(&mut self, start: Start) {
        match start {
            Start::Library => {}
            Start::Updated => self.island.toast(Toast {
                above: "FrameLite was updated".into(),
                title: format!("Version {}", env!("CARGO_PKG_VERSION")),
                below: "Your settings and wallpapers are unchanged.".into(),
                action: Some(("What's new", Undo::Notes)),
                ..Toast::default()
            }),
            Start::Updates => {
                self.go(Page::Settings);
                self.check_updates = true;
            }
        }
    }

    // -------------------------------------------------------- Actions

    fn go(&mut self, page: Page) {
        if self.page != page {
            self.page = page;
            self.since = self.now;
            self.search.set("");
            self.sheet = None;
            if page == Page::Settings {
                self.measure_cache();
            }
        }
    }

    fn scan(&mut self) {
        self.scanned = self.now;
        let (settings, teller) = (self.settings.clone(), self.teller.clone());
        thread::spawn(move || teller.tell(Event::Library(library::scan(&settings))));
    }

    fn measure_cache(&self) {
        let teller = self.teller.clone();
        thread::spawn(move || teller.tell(Event::Cache(library::cache_size())));
    }

    /// Writes the settings soon and tells the player.
    fn touch(&mut self, delay: f64) {
        self.save_at = Some(self.now + delay);
    }

    fn save_settings(&mut self) {
        self.save_at = None;
        if self.settings.save().is_err() {
            return self.failed("The settings could not be saved", "Is the disk full?");
        }
        tell_player(WM_RELOAD, 0);
    }

    fn save_selection(&mut self) {
        if self.selection.save().is_err() {
            return self.failed("The wallpaper could not be saved", "Is the disk full?");
        }
        // Without a running player there is nobody to tell.
        if !tell_player(WM_RELOAD, 0) {
            spawn_self(&[]);
        }
        self.selection_changed();
    }

    fn selection_changed(&mut self) {
        let first = self
            .monitors
            .iter()
            .find(|m| (m.bounds.x, m.bounds.y) == (0, 0));
        let id = first.or(self.monitors.first()).map_or("", |m| &m.id);
        self.current = self.selection.for_monitor(id).and_then(library::resolve);
    }

    fn failed(&mut self, title: &str, below: &str) {
        self.island.toast(Toast {
            symbol: icon::WARNING,
            above: "That did not work".into(),
            title: title.into(),
            below: below.into(),
            ..Toast::default()
        });
    }

    /// The names of the monitors that show this wallpaper.
    fn shown_on(&self, key: &str) -> Vec<String> {
        let shows = |m: &&Monitor| {
            let path = self.selection.for_monitor(&m.id);
            path.is_some_and(|p| library::normalized(p) == key)
        };
        self.monitors
            .iter()
            .filter(shows)
            .map(|m| m.id.clone())
            .collect()
    }

    fn set_wallpaper(&mut self, wallpaper: &Wallpaper, monitors: &[String]) {
        let before = self.selection.clone();
        let all: Vec<_> = self.monitors.iter().map(|m| m.id.clone()).collect();
        self.selection.set(&wallpaper.video, monitors, &all);
        self.save_selection();
        let everywhere = monitors.len() >= all.len();
        self.island.toast(Toast {
            picture: Some(Source::Video(wallpaper.video.clone())),
            above: "Now playing".into(),
            title: wallpaper.title.clone(),
            below: match (all.len(), everywhere, monitors.len()) {
                (0 | 1, ..) => "On your desktop".into(),
                (_, true, _) => "On all displays".into(),
                (_, _, 1) => "On one display".into(),
                (.., n) => format!("On {n} displays"),
            },
            action: Some(("Undo", Undo::Selection(before))),
            ..Toast::default()
        });
    }

    fn toggle_favorite(&mut self, key: &str) {
        let favorites = &mut self.settings.favorites;
        let before = favorites.len();
        favorites.retain(|f| f != key);
        if favorites.len() == before {
            favorites.push(key.to_owned());
        }
        self.touch(0.0);
    }

    fn add_videos(&mut self, files: Vec<PathBuf>) {
        let mut added = None;
        let mut wrong = 0;
        for file in files {
            match library::resolve(&file) {
                Some(new) => {
                    let known = self.library.wallpapers.iter().any(|w| w.key() == new.key());
                    if !known {
                        if new.workshop.is_none() && !library::is_download(&new.video) {
                            self.settings.videos.push(new.video.clone());
                        }
                        self.library.wallpapers.insert(0, new.clone());
                    }
                    added = Some(new);
                }
                None => wrong += 1,
            }
        }
        if let Some(new) = added {
            self.touch(0.0);
            self.sheet = None;
            self.go(Page::Library);
            self.island.toast(Toast {
                picture: Some(Source::Video(new.video.clone())),
                above: "Added to your library".into(),
                title: new.title.clone(),
                below: widgets::size_text(new.bytes),
                action: Some(("Set wallpaper", Undo::Play(new))),
                ..Toast::default()
            });
        } else if wrong > 0 {
            self.failed(
                "This is not a video",
                "FrameLite plays MP4, MOV, MKV, WebM, AVI and WMV files.",
            );
        }
    }

    fn pick_videos(&mut self) {
        let teller = self.teller.clone();
        self.later.push(Box::new(move |owner| {
            let files = tray::pick_files(Some(owner));
            if !files.is_empty() {
                teller.tell(Event::Dropped(files));
            }
        }));
    }

    /// Workshop wallpapers are unsubscribed and deleted; files of the user stay where they are.
    fn remove(&mut self, wallpaper: &Wallpaper) {
        let key = wallpaper.key();
        let before = self.selection.clone();
        if self.selection.forget(&wallpaper.video) {
            self.save_selection();
        }
        self.library.wallpapers.retain(|w| w.key() != key);
        self.settings.favorites.retain(|f| *f != key);
        let mut toast = Toast {
            symbol: icon::DELETE,
            above: "Removed".into(),
            title: wallpaper.title.clone(),
            ..Toast::default()
        };
        if let Some(id) = wallpaper.workshop {
            self.settings.removed.push(id);
            self.ask_steam(Request::Unsubscribe(id));
            toast.below = "Unsubscribed in the Steam Workshop.".into();
        } else if library::is_download(&wallpaper.video) {
            if recycle(&wallpaper.video) {
                toast.below = "The download is in the recycle bin.".into();
            } else {
                self.scan();
                return self.failed("The file could not be deleted", "Is it still in use?");
            }
        } else {
            let same = |v: &PathBuf| library::normalized(v) == key;
            self.settings.videos.retain(|v| !same(v));
            toast.below = "The video file stays where it is.".into();
            toast.action = Some(("Undo", Undo::Remove(wallpaper.video.clone(), before)));
        }
        self.touch(0.0);
        self.island.toast(toast);
    }

    fn undo(&mut self, what: Undo) {
        match what {
            Undo::Selection(before) => {
                self.selection = before;
                self.save_selection();
            }
            Undo::Remove(video, before) => {
                self.settings.videos.push(video);
                self.touch(0.0);
                if self.selection != before {
                    self.selection = before;
                    self.save_selection();
                }
                self.scan();
            }
            Undo::Play(wallpaper) => {
                let all: Vec<_> = self.monitors.iter().map(|m| m.id.clone()).collect();
                self.set_wallpaper(&wallpaper, &all);
            }
            Undo::Notes => open_link(&update::notes(env!("CARGO_PKG_VERSION"))),
            Undo::StartSteam => open_link("steam://open/main"),
        }
    }

    fn ask_steam(&mut self, request: Request) {
        let steam = self.steam.get_or_insert_with(|| {
            let teller = self.teller.clone();
            steam::start(move |news| {
                teller.tell(Event::Steam(news));
            })
        });
        let _ = steam.send(request);
    }

    fn get(&mut self, id: u64) {
        self.downloads.insert(id, 0.0);
        self.ask_steam(Request::Subscribe(id));
    }

    fn installed(&self, id: u64) -> Option<&Wallpaper> {
        let mut all = self.library.wallpapers.iter();
        all.find(|w| w.workshop == Some(id))
    }

    fn news(&mut self, news: News) {
        match news {
            News::Found {
                number,
                page,
                total,
                items,
            } => self.workshop.found(number, page, total, items),
            News::SearchFailed { number, trouble } => {
                self.workshop.failed(number, trouble, self.now);
            }
            News::Progress(id, done) => {
                if let Some(known) = self.downloads.get_mut(&id) {
                    *known = done;
                }
            }
            News::Installed(id) => {
                self.downloads.remove(&id);
                self.settings.removed.retain(|&r| r != id);
                self.touch(0.0);
                let new = library::workshop_folder(id).and_then(|f| library::resolve(&f));
                let Some(new) = new else {
                    return self.failed(
                        "The download is incomplete",
                        "Please try again, or check the wallpaper in Steam.",
                    );
                };
                self.library.wallpapers.retain(|w| w.key() != new.key());
                self.library.wallpapers.insert(0, new.clone());
                self.island.toast(Toast {
                    picture: Some(Source::Video(new.video.clone())),
                    above: "Download finished".into(),
                    title: new.title.clone(),
                    below: widgets::size_text(new.bytes),
                    action: Some(("Set wallpaper", Undo::Play(new))),
                    ..Toast::default()
                });
            }
            News::Removed => {}
            News::Failed(id, trouble) => {
                let removing = self.downloads.remove(&id).is_none();
                if removing {
                    // Steam still has it, so it must not disappear from here.
                    self.settings.removed.retain(|&r| r != id);
                    self.touch(0.0);
                    self.scan();
                }
                let title = if removing {
                    "Could not unsubscribe"
                } else {
                    "The download did not start"
                };
                self.failed(title, workshop_page::explain(trouble).1);
                if trouble == Trouble::SteamOff {
                    self.island.offer(("Start Steam", Undo::StartSteam));
                }
            }
        }
    }

    fn look_for_updates(&mut self) {
        self.update = Update::Checking;
        let teller = self.teller.clone();
        thread::spawn(move || teller.tell(Event::Release(update::newer())));
    }

    /// If it works, the new version closes this window.
    fn install_update(&mut self) {
        if let Update::Available(release) = std::mem::replace(&mut self.update, Update::Loading) {
            let teller = self.teller.clone();
            thread::spawn(move || {
                if let Err(e) = update::install(&release, false) {
                    teller.tell(Event::UpdateFailed(e));
                }
            });
        }
    }

    fn close_sheet(&mut self) {
        if let Some(sheet) = &mut self.sheet {
            sheet.open = false;
        }
    }

    // -------------------------------------------------------- Pictures

    /// A picture that fades in when it is there. The moving preview takes its place.
    fn art(
        &mut self,
        ui: &mut Ui,
        source: &Source,
        moving: Option<&Preview>,
        area: R,
        radius: f32,
        zoom: f32,
    ) {
        ui.c.round(area, radius, ui.t.card);
        let now = ui.now;
        if let Some((picture, since)) = self.pictures.get(source, now) {
            let show = ease_out((now - since) as f32 / 0.4);
            if show < 1.0 {
                ui.moving();
            }
            ui.c.picture(picture, area, radius, zoom, show);
        }
        if let (Some(stage), Some(moving)) = (&self.preview, moving)
            && stage.what == *moving
            && let Some((picture, since)) = &stage.picture
        {
            let show = ease_out((now - since) as f32 / 0.35);
            if show < 1.0 {
                ui.moving();
            }
            ui.c.picture(picture, area, radius, zoom, show);
        }
        ui.c.outline(area, radius, 1.0, ui.t.line);
    }

    /// Shows the next picture of the moving preview if it is time.
    fn step_preview(&mut self, ui: &mut Ui) {
        let Some(stage) = &mut self.preview else {
            return;
        };
        let new = match &mut stage.moving {
            Some(Moving::Video(live)) => live.next(),
            Some(Moving::Gif { frames, at, next }) => {
                let mut new = None;
                if ui.now >= *next {
                    let (pixels, seconds) = &frames[*at];
                    new = Some(pixels.clone());
                    *at = (*at + 1) % frames.len();
                    *next = (*next + seconds).max(ui.now);
                }
                ui.wake(*next);
                new
            }
            _ => None,
        };
        if let Some(pixels) = new {
            let same = stage.picture.as_ref();
            let fits = same.is_some_and(|(picture, _)| picture.update(&pixels));
            if !fits && let Ok(picture) = ui.c.upload(&pixels) {
                stage.picture = Some((picture, ui.now));
            }
        }
    }

    /// Starts or ends the moving preview, depending on what this frame wanted.
    fn choose_preview(&mut self, ui: &mut Ui) {
        /// Someone just passing by with the mouse needs no video.
        const PATIENCE: f64 = 0.22;
        let wanted = self.wanted.take().filter(|_| ui.m.active);
        if self.preview.as_ref().map(|s| &s.what) != wanted.as_ref() {
            self.preview = wanted.map(|what| Stage {
                what,
                since: ui.now,
                moving: None,
                picture: None,
            });
        }
        let Some(stage) = &mut self.preview else {
            return;
        };
        let start = stage.since + PATIENCE;
        if stage.moving.is_some() {
            return;
        }
        if ui.now < start {
            return ui.wake(start);
        }
        let teller = self.teller.clone();
        stage.moving = Some(match &stage.what {
            Preview::Video(path) => Moving::Video(Live::new(path.clone(), 960, teller)),
            Preview::Gif(url) => {
                pictures::load_clip(url.clone(), teller);
                Moving::Waiting
            }
        });
    }

    // -------------------------------------------------------- Frame of the window

    /// How far something has arrived that enters as the `index`th on a new page, 0 to 1.
    fn arrival(&self, ui: &mut Ui, index: usize) -> f32 {
        if ui.is_still() {
            return 1.0;
        }
        let start = self.since + 0.03 * index.min(14) as f64;
        let t = (ui.now - start) as f32 / 0.55;
        if t < 1.0 {
            ui.moving();
        }
        ease_out(t)
    }

    fn window_buttons(&mut self, ui: &mut Ui) {
        const SIZE: f32 = 36.0;
        let y = 32.0;
        let glyph = if ui.m.maximized {
            icon::RESTORE
        } else {
            icon::MAXIMIZE
        };
        for (i, glyph) in [icon::CLOSE, glyph, icon::MINIMIZE].into_iter().enumerate() {
            let center = (ui.w - 32.0 - i as f32 * (SIZE + 4.0), y);
            let this = id("window", i as u64);
            let area = R::around(center, SIZE, SIZE);
            let kind = if i == 1 { Kind::Maximize } else { Kind::Button };
            ui.hit(this, area, kind);
            let (hover, press) = (ui.hover(this), ui.press(this));
            let back = if i == 0 {
                ui.t.danger
            } else {
                ui.t.text.alpha(0.12)
            };
            ui.c.round(area, SIZE / 2.0, back.alpha(hover * (1.0 - 0.3 * press)));
            let front = if i == 0 {
                Color::hex(0xff_ffff)
            } else {
                ui.t.text
            };
            ui.c.icon(glyph, 10.5, center, ui.t.dim.mix(front, hover));
            ui.focus_ring(this, area, SIZE / 2.0);
            if ui.clicked(this) {
                self.later.push(Box::new(move |hwnd| {
                    // SAFETY: our own window.
                    unsafe {
                        match i {
                            0 => drop(PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))),
                            1 => shell::toggle_maximized(hwnd),
                            _ => drop(ShowWindow(hwnd, SW_MINIMIZE)),
                        }
                    }
                }));
            }
        }
    }

    /// Something to say in the middle of an empty page. Returns the number of the clicked button.
    fn notice(
        &mut self,
        ui: &mut Ui,
        symbol: char,
        title: &str,
        text: &str,
        buttons: &[(&str, char)],
    ) -> Option<usize> {
        let show = self.arrival(ui, 2);
        let old = ui.c.fade(show);
        let middle = (ui.w / 2.0, ui.h / 2.0 - 40.0 + 20.0 * (1.0 - show));
        ui.c.dot(middle, 38.0, ui.t.raised);
        ui.c.icon(symbol, 28.0, middle, ui.t.text);
        let line = |y: f32, h: f32| R::new(40.0, middle.1 + y, ui.w - 80.0, h);
        let center = Align::Center;
        ui.c.text(title, Font(22.0, BOLD), line(56.0, 32.0), center, ui.t.text);
        ui.c.text(
            text,
            Font(14.0, REGULAR),
            line(90.0, 22.0),
            center,
            ui.t.dim,
        );
        let widths: Vec<_> = buttons
            .iter()
            .map(|b| ui.button_width(b.0, Some(b.1)))
            .collect();
        let gap = 10.0;
        let total = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
        let mut x = middle.0 - total / 2.0;
        let mut picked = None;
        for (i, (text, symbol)) in buttons.iter().enumerate() {
            let area = R::new(x, middle.1 + 134.0, widths[i], 42.0);
            let look = if i == 0 {
                widgets::Look::Strong
            } else {
                widgets::Look::Soft
            };
            if ui.button(id("notice", i as u64), area, text, Some(*symbol), look) {
                picked = Some(i);
            }
            x += widths[i] + gap;
        }
        ui.c.unfade(old);
        picked
    }

    /// The large name of a page and a line below it.
    fn heading(&mut self, ui: &mut Ui, x: f32, y: f32, title: &str, below: &str) {
        let show = self.arrival(ui, 0);
        let old = ui.c.fade(show);
        let y = y + 16.0 * (1.0 - show);
        let area = R::new(x, y, ui.w / 2.0, 40.0);
        ui.c.text(title, Font(30.0, BOLD), area, Align::Start, ui.t.text);
        let area = R::new(x, y + 40.0, ui.w / 2.0, 22.0);
        ui.c.text(below, Font(13.0, SEMIBOLD), area, Align::Start, ui.t.faint);
        ui.c.unfade(old);
    }

    fn keys(&mut self, ui: &mut Ui) {
        for (i, (page, _)) in PAGES.iter().enumerate() {
            let digit = char::from(b'1' + i as u8);
            if ui.m.shortcut(digit) {
                self.go(*page);
            }
        }
        if ui.m.shortcut('F') {
            self.island.open_search();
            if self.page == Page::Settings {
                self.go(Page::Library);
            }
        }
        if ui.m.shortcut('O') {
            self.pick_videos();
        }
        if ui.m.take_key(VK_F5) {
            self.scan();
            self.workshop.restart();
            self.discover.restart();
        }
        // The innermost thing closes first; the island does this for itself.
        if !self.island.is_open() && ui.m.pressed_key(VK_ESCAPE) {
            if self.sheet.is_some() {
                self.close_sheet();
            } else if !self.search.text.is_empty() {
                self.search.set("");
            }
        }
        // Whoever just starts typing is looking for something.
        let typed = ui.m.typed.trim().to_owned();
        if !typed.is_empty()
            && ui.m.focus == 0
            && self.sheet.is_none()
            && self.page != Page::Settings
            && !self.island.is_open()
        {
            self.island.open_search();
        }
    }
}

/// Left and right of the contents.
const MARGIN: f32 = 36.0;
/// Where the contents begin; above is the island.
const TOP: f32 = 104.0;

impl Scene for App {
    fn draw(&mut self, ui: &mut Ui) {
        self.now = ui.now;
        ui.t = if self.settings.dark {
            &theme::AMOLED
        } else {
            &theme::LIGHT
        };
        for (source, pixels) in std::mem::take(&mut self.arrived) {
            self.pictures.arrived(ui.c, source, pixels.as_ref(), ui.now);
        }
        if std::mem::take(&mut self.check_updates) {
            self.look_for_updates();
        }
        self.keys(ui);
        self.step_preview(ui);

        // Below everything: an empty click takes the focus away.
        ui.hit(id("page", 0), R::new(0.0, 0.0, ui.w, ui.h), Kind::Wall);
        match self.page {
            Page::Library => self.draw_library(ui),
            Page::Workshop => self.draw_workshop(ui),
            Page::Discover => self.draw_discover(ui),
            Page::Settings => self.draw_settings(ui),
        }
        // What scrolls away disappears under the island.
        let shade = R::new(0.0, 0.0, ui.w, TOP - 6.0);
        ui.c.fill(R { h: 40.0, ..shade }, ui.t.back);
        let fade = R::new(0.0, 40.0, ui.w, shade.h - 40.0);
        ui.c.gradient(fade, 0.0, ui.t.back, ui.t.back.alpha(0.0));

        self.draw_sheet(ui);

        ui.hit(id("drag", 0), R::new(0.0, 0.0, ui.w, 64.0), Kind::Drag);
        let name = R::new(MARGIN - 8.0, 16.0, 120.0, 32.0);
        ui.c.text(
            "FrameLite",
            Font(14.0, SEMIBOLD),
            name,
            Align::Start,
            ui.t.dim,
        );
        self.window_buttons(ui);
        self.draw_island(ui);
        ui.draw_tip();
        self.choose_preview(ui);

        match self.save_at {
            Some(at) if ui.now >= at => self.save_settings(),
            Some(at) => ui.wake(at),
            None => {}
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::NewCanvas => {
                self.pictures.clear();
                self.preview = None;
            }
            Event::Active(true) => {
                // Something may have been subscribed or deleted elsewhere in the meantime.
                if self.now - self.scanned > 3.0 {
                    self.scan();
                }
            }
            Event::Active(false) | Event::Frame | Event::Done(_) => {}
            Event::Monitors => {
                self.monitors = desktop::monitors();
                self.selection_changed();
            }
            Event::Player => {
                self.status = player_status();
                // The slideshow changes the selection by itself.
                let selection = load_selection();
                if selection != self.selection {
                    self.selection = selection;
                    self.selection_changed();
                    // It may be a video that was added on the command line.
                    let saved = Settings::load();
                    if self.save_at.is_none() {
                        self.settings = saved;
                    } else {
                        let known = &mut self.settings.videos;
                        let new = saved.videos.into_iter().filter(|v| !known.contains(v));
                        let new: Vec<_> = new.collect();
                        known.extend(new);
                    }
                    self.scan();
                }
            }
            Event::Show(why) => {
                if why == Start::Updates as usize {
                    self.started(Start::Updates);
                } else if why == Start::Updated as usize {
                    self.started(Start::Updated);
                }
            }
            Event::Dropped(files) => self.add_videos(files),
            Event::Picture(source, pixels) => self.arrived.push((source, pixels)),
            Event::Clip(url, frames) => {
                if let Some(stage) = &mut self.preview
                    && stage.what == Preview::Gif(url)
                    && !frames.is_empty()
                {
                    stage.moving = Some(Moving::Gif {
                        frames,
                        at: 0,
                        next: 0.0,
                    });
                }
            }
            Event::Library(library) => {
                if !self.loaded {
                    self.loaded = true;
                    // The first cards should be seen arriving.
                    self.since = self.now;
                }
                self.library = library;
                // What was removed while the search was running.
                let removed = &self.settings.removed;
                self.library
                    .wallpapers
                    .retain(|w| !w.workshop.is_some_and(|id| removed.contains(&id)));
            }
            Event::Found(number, page, result) => {
                self.discover.found(number, page, result);
            }
            Event::Progress(video, done) => self.discover.progress(&video, done),
            Event::Downloaded(video, result) => self.downloaded(video, result),
            Event::Tools(result) => self.tools_ready(result),
            Event::Cache(bytes) => self.cache = Some(bytes),
            Event::Steam(news) => self.news(news),
            Event::Release(result) => {
                self.update = match result {
                    Ok(Some(release)) => Update::Available(release),
                    Ok(None) => Update::Current,
                    Err(e) => Update::Failed(e),
                }
            }
            Event::UpdateFailed(e) => self.update = Update::Failed(e),
        }
    }

    fn back(&self) -> Color {
        if self.settings.dark {
            theme::AMOLED.back
        } else {
            theme::LIGHT.back
        }
    }

    fn later(&mut self) -> Vec<Later> {
        std::mem::take(&mut self.later)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.save_at.is_some() {
            self.save_settings();
        }
    }
}

/// Cards of the same size in rows that fill the width.
#[derive(Clone, Copy)]
struct Grid {
    columns: usize,
    card: (f32, f32),
    gap: f32,
}

impl Grid {
    /// `ratio`: height by width of the picture. `text`: height of the lines below it.
    fn new(width: f32, smallest: f32, gap: f32, ratio: f32, text: f32) -> Self {
        let columns = (((width + gap) / (smallest + gap)) as usize).max(1);
        let w = (width - gap * (columns - 1) as f32) / columns as f32;
        Self {
            columns,
            card: (w, w * ratio + text),
            gap,
        }
    }

    fn cell(&self, index: usize) -> (f32, f32) {
        let (row, column) = (index / self.columns, index % self.columns);
        (
            MARGIN + column as f32 * (self.card.0 + self.gap),
            row as f32 * (self.card.1 + self.gap),
        )
    }

    fn height(&self, count: usize) -> f32 {
        count.div_ceil(self.columns) as f32 * (self.card.1 + self.gap)
    }
}

/// Moves a file to the recycle bin.
fn recycle(path: &Path) -> bool {
    use windows::Win32::UI::Shell::*;
    // The list of files ends with two zeros.
    let mut from: Vec<u16> = path
        .to_string_lossy()
        .replace('/', "\\")
        .encode_utf16()
        .collect();
    from.extend([0, 0]);
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    // SAFETY: the list outlives the call.
    unsafe { SHFileOperationW(&mut operation) == 0 }
}

fn show_in_folder(path: &Path) {
    let path = path.to_string_lossy().replace('/', "\\");
    // SAFETY: the list belongs to us until it is freed.
    unsafe {
        use windows::Win32::UI::Shell::*;
        let list = ILCreateFromPathW(&HSTRING::from(path));
        if !list.is_null() {
            let _ = SHOpenFolderAndSelectItems(list, None, 0);
            ILFree(Some(list));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grids_fill_the_width() {
        for width in [400.0, 808.0, 1108.0, 3000.0] {
            let grid = Grid::new(width, 250.0, 18.0, 9.0 / 16.0, 50.0);
            let last = grid.cell(grid.columns - 1).0 + grid.card.0;
            assert!((last - MARGIN - width).abs() < 0.01);
            assert!(grid.card.0 >= 250.0);
        }
        let grid = Grid::new(808.0, 250.0, 18.0, 1.0, 50.0);
        assert_eq!(grid.columns, 3);
        assert_eq!(grid.height(7), 3.0 * (grid.card.1 + 18.0));
        assert_eq!(grid.cell(3).0, MARGIN);
    }
}
