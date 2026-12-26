//! The Steam Workshop of Wallpaper Engine, through the running Steam client.
//!
//! Steam only talks to programs that belong to a game, so we load the library that Wallpaper Engine
//! ships and speak for it, with the account that is signed in. Searching, subscribing and
//! downloading all happen inside Steam, exactly as if Wallpaper Engine had asked for it.
//!
//! Everything runs on one thread of its own; pages send a `Request` and get a `News` back.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows::core::{HSTRING, PCSTR};

use crate::library;

pub const WALLPAPER_ENGINE: u32 = 431_960;
/// Steam sends this many results per page.
pub const PAGE_SIZE: usize = 50;
/// How long Steam may take for one answer.
const PATIENCE: Duration = Duration::from_secs(20);
/// How often the progress of downloads is read.
const PROGRESS: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    Trending,
    Popular,
    TopRated,
    Newest,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Search {
    pub text: String,
    pub order: Order,
    pub genre: Option<&'static str>,
    pub all_ratings: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: u64,
    pub title: String,
    pub description: String,
    pub preview: String,
    pub bytes: u64,
    pub subscribers: u64,
    /// 0 to 1.
    pub score: f32,
    /// For example "3840 x 2160".
    pub resolution: Option<String>,
    pub genre: Option<String>,
}

pub enum Request {
    /// `number` comes back with the answer, so late answers to old searches can be told apart.
    Find {
        number: u64,
        search: Search,
        page: u32,
    },
    Subscribe(u64),
    Unsubscribe(u64),
}

/// Why the Workshop cannot be used right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Wallpaper Engine is not installed.
    Missing,
    /// Steam is closed or nobody is signed in.
    SteamOff,
    /// The account does not own Wallpaper Engine.
    NotOwned,
    /// Steam did not answer.
    Silent,
}

pub enum News {
    Found {
        number: u64,
        page: u32,
        total: u32,
        items: Vec<Item>,
    },
    SearchFailed {
        number: u64,
        trouble: Trouble,
    },
    /// 0 to 1.
    Progress(u64, f32),
    Installed(u64),
    Removed,
    /// Subscribing or unsubscribing did not work.
    Failed(u64, Trouble),
}

/// Starts the thread. `tell` is called from there. When all senders are gone, it signs off and ends.
pub fn start(tell: impl Fn(News) + Send + 'static) -> Sender<Request> {
    let (sender, requests) = channel();
    thread::spawn(move || work(&requests, &tell));
    sender
}

struct Download {
    id: u64,
    /// Steam says nothing when a download is stuck, so remember when it last moved.
    moved: Instant,
    done: f32,
}

fn work(requests: &Receiver<Request>, tell: &impl Fn(News)) {
    let mut steam: Option<Steam> = None;
    let mut downloads: Vec<Download> = Vec::new();
    loop {
        // Steam expects to be asked for news now and then, even without a request.
        let pause = if downloads.is_empty() {
            Duration::from_secs(1)
        } else {
            PROGRESS
        };
        let request = match requests.recv_timeout(pause) {
            Ok(request) => Some(request),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Some(request) = request {
            // Steam may have been closed and opened again since.
            if steam.as_ref().is_some_and(|s| !s.is_alive()) {
                steam = None;
            }
            let connected = match steam.take() {
                Some(steam) => Ok(steam),
                None => Steam::connect(),
            };
            match connected {
                Ok(connected) => {
                    answer(&connected, request, &mut downloads, tell);
                    steam = Some(connected);
                }
                Err(trouble) => tell(match request {
                    Request::Find { number, .. } => News::SearchFailed { number, trouble },
                    Request::Subscribe(id) | Request::Unsubscribe(id) => News::Failed(id, trouble),
                }),
            }
        }
        let Some(steam) = &steam else {
            downloads.clear();
            continue;
        };
        steam.run_callbacks();
        downloads.retain_mut(|download| follow(steam, download, tell));
    }
}

fn answer(steam: &Steam, request: Request, downloads: &mut Vec<Download>, tell: &impl Fn(News)) {
    match request {
        Request::Find {
            number,
            search,
            page,
        } => tell(match steam.find(&search, page) {
            Some((total, items)) => News::Found {
                number,
                page,
                total,
                items,
            },
            None => News::SearchFailed {
                number,
                trouble: Trouble::Silent,
            },
        }),
        Request::Subscribe(id) => {
            if downloads.iter().any(|d| d.id == id) {
                return;
            }
            if steam.subscribe(id) {
                tell(News::Progress(id, 0.0));
                downloads.push(Download {
                    id,
                    moved: Instant::now(),
                    done: 0.0,
                });
            } else {
                tell(News::Failed(id, Trouble::Silent));
            }
        }
        Request::Unsubscribe(id) => {
            downloads.retain(|d| d.id != id);
            tell(if steam.unsubscribe(id) {
                News::Removed
            } else {
                News::Failed(id, Trouble::Silent)
            });
        }
    }
}

/// False when there is nothing more to follow.
fn follow(steam: &Steam, download: &mut Download, tell: &impl Fn(News)) -> bool {
    const STUCK: Duration = Duration::from_secs(120);
    let id = download.id;
    let state = steam.item_state(id);
    if state & STATE_INSTALLED != 0 && state & (STATE_NEEDS_UPDATE | STATE_DOWNLOADING) == 0 {
        tell(News::Installed(id));
        return false;
    }
    let done = steam.progress(id).max(download.done);
    if done > download.done {
        download.done = done;
        download.moved = Instant::now();
        tell(News::Progress(id, done));
    } else if download.moved.elapsed() > STUCK {
        tell(News::Failed(id, Trouble::Silent));
        return false;
    }
    true
}

/// Any search result that is not a plain genre.
fn is_resolution(tag: &str) -> bool {
    tag.contains(" x ") || tag.ends_with("resolution")
}

pub const GENRES: [&str; 20] = [
    "Abstract",
    "Animal",
    "Anime",
    "Cartoon",
    "CGI",
    "Cyberpunk",
    "Fantasy",
    "Game",
    "Landscape",
    "Medieval",
    "Memes",
    "Music",
    "Nature",
    "Pixel art",
    "Relaxing",
    "Retro",
    "Sci-Fi",
    "Sports",
    "Technology",
    "Vehicle",
];

// ---------------------------------------------------------------- The Steam library

type Call = u64;
type Query = u64;
type This = *mut c_void;

const STATE_INSTALLED: u32 = 4;
const STATE_NEEDS_UPDATE: u32 = 8;
const STATE_DOWNLOADING: u32 = 16;
const RESULT_OK: i32 = 1;

/// Declares the functions we use and loads them all, or none.
macro_rules! functions {
    ($($name:ident = $symbol:literal: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Functions { $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }

        impl Functions {
            /// # Safety
            /// `library` must be Valve's `steam_api64.dll`.
            unsafe fn load(library: HMODULE) -> Option<Self> {
                // SAFETY: the signatures follow Valve's `steam_api_flat.h`.
                unsafe {
                    Some(Self {
                        $($name: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            unsafe extern "C" fn($($arg),*) $(-> $ret)?,
                        >(GetProcAddress(library, PCSTR(concat!($symbol, "\0").as_ptr()))?),)*
                    })
                }
            }
        }
    };
}

functions! {
    init = "SteamAPI_InitFlat": fn(*mut c_char) -> i32;
    shutdown = "SteamAPI_Shutdown": fn();
    run_callbacks = "SteamAPI_RunCallbacks": fn();
    logged_on = "SteamAPI_ISteamUser_BLoggedOn": fn(This) -> bool;
    owned = "SteamAPI_ISteamApps_BIsSubscribed": fn(This) -> bool;
    call_done = "SteamAPI_ISteamUtils_IsAPICallCompleted": fn(This, Call, *mut bool) -> bool;
    call_result = "SteamAPI_ISteamUtils_GetAPICallResult":
        fn(This, Call, *mut c_void, i32, i32, *mut bool) -> bool;
    new_query = "SteamAPI_ISteamUGC_CreateQueryAllUGCRequestPage":
        fn(This, i32, i32, u32, u32, u32) -> Query;
    add_tag = "SteamAPI_ISteamUGC_AddRequiredTag": fn(This, Query, *const c_char) -> bool;
    set_text = "SteamAPI_ISteamUGC_SetSearchText": fn(This, Query, *const c_char) -> bool;
    set_days = "SteamAPI_ISteamUGC_SetRankedByTrendDays": fn(This, Query, u32) -> bool;
    set_cache = "SteamAPI_ISteamUGC_SetAllowCachedResponse": fn(This, Query, u32) -> bool;
    send_query = "SteamAPI_ISteamUGC_SendQueryUGCRequest": fn(This, Query) -> Call;
    query_item = "SteamAPI_ISteamUGC_GetQueryUGCResult": fn(This, Query, u32, *mut c_void) -> bool;
    query_preview = "SteamAPI_ISteamUGC_GetQueryUGCPreviewURL":
        fn(This, Query, u32, *mut c_char, u32) -> bool;
    query_number = "SteamAPI_ISteamUGC_GetQueryUGCStatistic":
        fn(This, Query, u32, i32, *mut u64) -> bool;
    end_query = "SteamAPI_ISteamUGC_ReleaseQueryUGCRequest": fn(This, Query) -> bool;
    subscribe = "SteamAPI_ISteamUGC_SubscribeItem": fn(This, u64) -> Call;
    unsubscribe = "SteamAPI_ISteamUGC_UnsubscribeItem": fn(This, u64) -> Call;
    download = "SteamAPI_ISteamUGC_DownloadItem": fn(This, u64, bool) -> bool;
    item_state = "SteamAPI_ISteamUGC_GetItemState": fn(This, u64) -> u32;
    item_progress = "SteamAPI_ISteamUGC_GetItemDownloadInfo":
        fn(This, u64, *mut u64, *mut u64) -> bool;
}

/// Finds an interface whose version is part of its name: a newer Wallpaper Engine may ship a newer
/// library.
unsafe fn interface(library: HMODULE, name: &str, oldest: u32) -> Option<This> {
    // SAFETY: these functions take nothing and return a pointer that lives until the shutdown.
    unsafe {
        (oldest..oldest + 20).find_map(|version| {
            let symbol = CString::new(format!("SteamAPI_{name}_v{version:03}")).ok()?;
            let get = GetProcAddress(library, PCSTR(symbol.as_ptr().cast()))?;
            let get: unsafe extern "C" fn() -> This = std::mem::transmute(get);
            Some(get()).filter(|this| !this.is_null())
        })
    }
}

struct Steam {
    api: Functions,
    ugc: This,
    utils: This,
    user: This,
}

impl Drop for Steam {
    fn drop(&mut self) {
        // SAFETY: signs off once; the interfaces are not used afterwards.
        unsafe { (self.api.shutdown)() }
    }
}

fn library_file() -> Option<PathBuf> {
    let in_folder = "steamapps/common/wallpaper_engine/bin/steam_api64.dll";
    let mut files = library::steam_libraries()
        .into_iter()
        .map(|root| root.join(in_folder));
    files.find(|file| file.is_file())
}

fn load(file: &Path) -> Option<(HMODULE, Functions)> {
    // SAFETY: Valve's library from the user's own Wallpaper Engine; it stays loaded.
    unsafe {
        let path = std::path::absolute(file).ok()?;
        let library = LoadLibraryExW(
            &HSTRING::from(path.as_path()),
            None,
            LOAD_WITH_ALTERED_SEARCH_PATH,
        )
        .ok()?;
        Some((library, Functions::load(library)?))
    }
}

impl Steam {
    fn connect() -> Result<Self, Trouble> {
        let file = library_file().ok_or(Trouble::Missing)?;
        // SAFETY: only this thread and its children read the environment from here on; the program
        // itself reads no variables that change.
        unsafe {
            for name in ["SteamAppId", "SteamGameId"] {
                std::env::set_var(name, WALLPAPER_ENGINE.to_string());
            }
        }
        let (library, api) = load(&file).ok_or(Trouble::Missing)?;
        // SAFETY: `api` was loaded from `library`; the error text has the size Valve prescribes.
        unsafe {
            let mut error = [0 as c_char; 1024];
            if (api.init)(error.as_mut_ptr()) != 0 {
                return Err(Trouble::SteamOff);
            }
            let find = |name, oldest| interface(library, name, oldest);
            let (Some(ugc), Some(utils), Some(user), Some(apps)) = (
                find("SteamUGC", 16),
                find("SteamUtils", 10),
                find("SteamUser", 21),
                find("SteamApps", 8),
            ) else {
                (api.shutdown)();
                return Err(Trouble::Silent);
            };
            let steam = Self {
                api,
                ugc,
                utils,
                user,
            };
            if !(steam.api.owned)(apps) {
                return Err(Trouble::NotOwned);
            }
            if !steam.is_alive() {
                return Err(Trouble::SteamOff);
            }
            Ok(steam)
        }
    }

    fn is_alive(&self) -> bool {
        // SAFETY: `user` belongs to this connection.
        unsafe { (self.api.logged_on)(self.user) }
    }

    fn run_callbacks(&self) {
        // SAFETY: only this thread talks to Steam.
        unsafe { (self.api.run_callbacks)() }
    }

    /// Waits for the answer to `call`: `size` bytes of the structure with the number `kind`.
    fn wait(&self, call: Call, kind: i32, size: usize) -> Option<Vec<u8>> {
        let since = Instant::now();
        let mut failed = false;
        let mut answer = vec![0u8; size];
        // SAFETY: `answer` is as large as we say; Steam checks the size against its own.
        unsafe {
            while !(self.api.call_done)(self.utils, call, &mut failed) {
                if call == 0 || since.elapsed() > PATIENCE {
                    return None;
                }
                self.run_callbacks();
                thread::sleep(Duration::from_millis(10));
            }
            let ok = (self.api.call_result)(
                self.utils,
                call,
                answer.as_mut_ptr().cast(),
                size as i32,
                kind,
                &mut failed,
            );
            (ok && !failed).then_some(answer)
        }
    }

    /// The number of all matches and the ones on this page (from 1).
    fn find(&self, search: &Search, page: u32) -> Option<(u32, Vec<Item>)> {
        const BY_VOTE: i32 = 0;
        const BY_DATE: i32 = 1;
        const BY_TREND: i32 = 3;
        const BY_TEXT: i32 = 11;
        const BY_SUBSCRIBERS: i32 = 12;
        const ITEMS: i32 = 0;
        const QUERY_COMPLETED: i32 = 3401;
        // Handle, result, count, total, cached flag, cursor.
        const ANSWER_SIZE: usize = 280;

        let text = CString::new(search.text.trim()).ok()?;
        let order = match search.order {
            _ if !text.is_empty() => BY_TEXT,
            Order::Trending => BY_TREND,
            Order::Popular => BY_SUBSCRIBERS,
            Order::TopRated => BY_VOTE,
            Order::Newest => BY_DATE,
        };
        // SAFETY: all texts live through the calls; the query is released at the end.
        unsafe {
            let app = WALLPAPER_ENGINE;
            let query = (self.api.new_query)(self.ugc, order, ITEMS, app, app, page);
            let tag = |tag: &str| {
                if let Ok(tag) = CString::new(tag) {
                    (self.api.add_tag)(self.ugc, query, tag.as_ptr());
                }
            };
            tag("Video");
            if !search.all_ratings {
                tag("Everyone");
            }
            if let Some(genre) = search.genre {
                tag(genre);
            }
            if order == BY_TREND {
                (self.api.set_days)(self.ugc, query, 7);
            }
            if !text.is_empty() {
                (self.api.set_text)(self.ugc, query, text.as_ptr());
            }
            (self.api.set_cache)(self.ugc, query, 300);
            let call = (self.api.send_query)(self.ugc, query);
            let answer = self.wait(call, QUERY_COMPLETED, ANSWER_SIZE);
            let found = answer
                .filter(|a| number(a, 8) as i32 == RESULT_OK)
                .map(|a| {
                    let items = (0..number(&a, 12)).filter_map(|i| self.read_item(query, i));
                    (number(&a, 16), items.collect())
                });
            (self.api.end_query)(self.ugc, query);
            found
        }
    }

    fn read_item(&self, query: Query, index: u32) -> Option<Item> {
        // Valve's structure is about 9.8 KB; newer versions only grow at the end.
        let mut data = vec![0u64; 4096];
        let mut url = [0 as c_char; 1024];
        let mut subscribers = 0;
        // SAFETY: the buffers are larger than what Steam writes, and aligned.
        let (data, preview) = unsafe {
            if !(self.api.query_item)(self.ugc, query, index, data.as_mut_ptr().cast()) {
                return None;
            }
            let size = url.len() as u32;
            (self.api.query_preview)(self.ugc, query, index, url.as_mut_ptr(), size);
            const SUBSCRIPTIONS: i32 = 0;
            (self.api.query_number)(self.ugc, query, index, SUBSCRIPTIONS, &mut subscribers);
            let bytes = std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len() * 8);
            (bytes, CStr::from_ptr(url.as_ptr()))
        };
        parse_item(data, preview.to_string_lossy().into_owned(), subscribers)
    }

    fn change(&self, call: Call, kind: i32) -> bool {
        // The result and, after padding, the number of the item.
        self.wait(call, kind, 16)
            .is_some_and(|a| number(&a, 0) as i32 == RESULT_OK)
    }

    fn subscribe(&self, id: u64) -> bool {
        const SUBSCRIBED: i32 = 1313;
        // SAFETY: plain values.
        unsafe {
            let done = self.change((self.api.subscribe)(self.ugc, id), SUBSCRIBED);
            if done {
                // Otherwise Steam starts whenever it likes. It refuses if the files are still there.
                (self.api.download)(self.ugc, id, true);
            }
            done
        }
    }

    fn unsubscribe(&self, id: u64) -> bool {
        const UNSUBSCRIBED: i32 = 1315;
        // SAFETY: plain values.
        unsafe { self.change((self.api.unsubscribe)(self.ugc, id), UNSUBSCRIBED) }
    }

    fn item_state(&self, id: u64) -> u32 {
        // SAFETY: plain values.
        unsafe { (self.api.item_state)(self.ugc, id) }
    }

    fn progress(&self, id: u64) -> f32 {
        let (mut done, mut total) = (0, 0);
        // SAFETY: both numbers are writable.
        let known = unsafe { (self.api.item_progress)(self.ugc, id, &mut done, &mut total) };
        if known && total > 0 {
            (done as f64 / total as f64) as f32
        } else {
            0.0
        }
    }
}

fn number(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap_or_default())
}

fn text(data: &[u8], at: usize, size: usize) -> String {
    let field = &data[at..at + size];
    let len = field.iter().position(|&b| b == 0).unwrap_or(size);
    String::from_utf8_lossy(&field[..len]).trim().to_owned()
}

/// Reads Valve's `SteamUGCDetails_t`; the numbers are the positions of its fields.
fn parse_item(data: &[u8], preview: String, subscribers: u64) -> Option<Item> {
    if number(data, 8) as i32 != RESULT_OK || data[8184] != 0 {
        return None;
    }
    let id = u64::from(number(data, 4)) << 32 | u64::from(number(data, 0));
    let tags = text(data, 8187, 1025);
    let mut tags = tags.split(',').map(str::trim);
    let genre = tags
        .clone()
        .find(|tag| GENRES.contains(tag))
        .map(str::to_owned);
    let resolution = tags.find(|tag| is_resolution(tag)).map(str::to_owned);
    let title = text(data, 24, 129);
    Some(Item {
        id,
        title: if title.is_empty() {
            "Untitled".to_owned()
        } else {
            title
        },
        description: plain(&text(data, 153, 8000)),
        preview,
        bytes: u64::from(number(data, 9492)),
        subscribers,
        score: f32::from_bits(number(data, 9764)).clamp(0.0, 1.0),
        resolution: resolution.filter(|r| r.contains(" x ")),
        genre,
    })
}

/// Descriptions contain Steam's markup, such as `[b]bold[/b]`, and many empty lines.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('[') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let tag = rest.find(']').map(|end| &rest[1..end]);
        let is_tag = |t: &str| {
            let name = t.trim_start_matches('/').split('=').next().unwrap_or("");
            matches!(
                name,
                "b" | "i"
                    | "u"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "url"
                    | "img"
                    | "list"
                    | "olist"
                    | "*"
                    | "hr"
                    | "quote"
                    | "code"
                    | "spoiler"
                    | "strike"
                    | "table"
                    | "tr"
                    | "td"
                    | "th"
                    | "noparse"
                    | "previewyoutube"
            )
        };
        match tag {
            Some(tag) if is_tag(tag) => rest = &rest[tag.len() + 2..],
            _ => {
                out.push('[');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    let lines: Vec<_> = out
        .lines()
        .map(str::trim)
        // Lines of dashes only separate.
        .filter(|l| l.chars().any(char::is_alphanumeric))
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_is_read_from_the_right_places() {
        let mut data = vec![0u8; 9800];
        let mut put = |at: usize, bytes: &[u8]| data[at..at + bytes.len()].copy_from_slice(bytes);
        put(0, &3_859_055_179_u64.to_le_bytes());
        put(8, &1i32.to_le_bytes());
        put(24, " 雑魚 Café\0rubbish".as_bytes());
        put(153, b"[h1]Hi[/h1]\r\n\r\n-----\r\n[b]you[/b] [sic]\0");
        put(8187, b"Video,Pixel art,Wallpaper,3840 x 2160,Everyone\0");
        put(9492, &5_911_926_u32.to_le_bytes());
        put(9764, &0.75f32.to_le_bytes());
        let item = parse_item(&data, "https://x/y".to_owned(), 7).unwrap();
        assert_eq!(item.id, 3_859_055_179);
        assert_eq!(item.title, "雑魚 Café");
        assert_eq!(item.description, "Hi\nyou [sic]");
        assert_eq!(item.resolution.as_deref(), Some("3840 x 2160"));
        assert_eq!(item.genre.as_deref(), Some("Pixel art"));
        assert_eq!(
            (item.bytes, item.score, item.subscribers),
            (5_911_926, 0.75, 7)
        );
        // Banned items and failed lookups are left out.
        data[8184] = 1;
        assert!(parse_item(&data, String::new(), 0).is_none());
        assert!(parse_item(&[0; 9800], String::new(), 0).is_none());
    }

    #[test]
    fn markup_is_removed_but_brackets_stay() {
        assert_eq!(
            plain("[url=https://a.b]link[/url] [4K] [oops"),
            "link [4K] [oops"
        );
    }

    /// Needs Steam and Wallpaper Engine: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn steam_finds_wallpapers() {
        let steam = Steam::connect().ok().unwrap();
        for order in [
            Order::Trending,
            Order::Popular,
            Order::TopRated,
            Order::Newest,
        ] {
            let search = Search {
                order,
                genre: Some("Nature"),
                ..Search::default()
            };
            let (total, items) = steam.find(&search, 1).unwrap();
            assert!(total > 1000 && items.len() > PAGE_SIZE / 2, "{order:?}");
            assert!(items.iter().all(|i| i.preview.starts_with("https://")));
            assert!(items.iter().all(|i| i.bytes > 0 && !i.title.is_empty()));
        }
        let search = Search {
            text: "cozy winter".to_owned(),
            ..Search::default()
        };
        let (_, items) = steam.find(&search, 1).unwrap();
        assert!(
            items
                .iter()
                .any(|i| i.title.to_lowercase().contains("winter"))
        );
    }
}
