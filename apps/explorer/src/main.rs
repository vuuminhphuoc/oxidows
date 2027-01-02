#![forbid(unsafe_code)]
// Release builds on Windows run without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod dnd;
mod focus;
mod gallery;
mod grid;
mod home;
mod in_use;
mod keys;
mod menus;
mod nearby;
mod origin;
mod pane;
mod quick;
mod settings;
mod split;
mod undo;
mod view;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use explorer_core::{Entry, History, Place, SortKey, child_path, classify, parent_path, unique_name, validate_name};
use explorer_sys::{Drive, FileOp};

/// Letters typed closer together than this belong to one name.
const TYPE_AHEAD: Duration = Duration::from_millis(900);

/// Results from worker threads. Listing messages carry the generation they were started for,
/// so batches from a folder the user already left are dropped.
enum Msg {
    Batch(u64, Vec<Entry>),
    /// Finished listing: error text and whether signing in could fix it.
    Done(u64, Result<(), (String, bool)>, Duration),
    SearchBackend(&'static str),
    /// A sign-in to a share finished.
    Connected(PathBuf, std::io::Result<()>),
    Drives(Vec<Drive>),
    /// Phones and other devices under This PC.
    Devices(Vec<explorer_sys::ShellDevice>),
    /// A file operation finished, with what it did if that can be undone.
    OpDone(String, std::io::Result<bool>, undo::After),
    /// The watched folder changed on disk.
    Changed(PathBuf),
    Icon(IconKey, Option<explorer_sys::IconImage>),
    Thumb(PathBuf, Option<explorer_sys::IconImage>),
    /// Every `Prop::ALL` value of one file.
    Props(PathBuf, Vec<String>),
    /// Subfolder names for the navigation tree, and display names of shell folders among them.
    Tree(PathBuf, Vec<String>, Vec<(PathBuf, String)>),
    Preview(PathBuf, pane::PreviewData),
    /// The split pane's listing (same generation scheme as `Batch` and `Done`) and watcher.
    SplitBatch(u64, Vec<Entry>),
    SplitDone(u64, Result<(), String>),
    SplitChanged(PathBuf),
}

/// Icons are cached per extension; only files that carry their own icon get one each.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum IconKey {
    Dir,
    Ext(String),
    File(PathBuf),
}

impl IconKey {
    /// Items that may look different from others of their type get their own icon, with the
    /// shell's overlays: links and junctions (arrow), cloud files (OneDrive status), and
    /// folders marked read-only/system, which is how a desktop.ini custom icon is enabled.
    pub fn for_entry(e: &Entry, dir: &Path) -> Self {
        use explorer_core::attr;
        const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
        let cloud = e.attrs & (attr::OFFLINE | attr::PINNED | attr::UNPINNED | RECALL_ON_DATA_ACCESS) != 0;
        if e.link || cloud || (e.is_dir && e.attrs & (attr::READONLY | attr::SYSTEM) != 0) {
            return IconKey::File(dir.join(&e.name));
        }
        if e.is_dir {
            return IconKey::Dir;
        }
        let ext = e.extension();
        if matches!(ext.as_str(), "exe" | "lnk" | "ico" | "url" | "msc" | "cpl" | "scr") {
            IconKey::File(dir.join(&e.name))
        } else {
            IconKey::Ext(ext)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    ExtraLarge,
    Large,
    Medium,
    Small,
    List,
    Details,
    Tiles,
    Content,
}

/// Thumbnails and icons are often drawn smaller than they are (a 96 px thumbnail in Medium
/// icons): mipmaps keep their edges smooth instead of jagged.
const SMOOTH: egui::TextureOptions =
    egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };

impl ViewMode {
    /// In Explorer's order, with their Ctrl+Shift+number shortcuts.
    pub const ALL: [(ViewMode, &'static str, &'static str); 8] = [
        (ViewMode::ExtraLarge, "Extra large icons", "Ctrl+Shift+1"),
        (ViewMode::Large, "Large icons", "Ctrl+Shift+2"),
        (ViewMode::Medium, "Medium icons", "Ctrl+Shift+3"),
        (ViewMode::Small, "Small icons", "Ctrl+Shift+4"),
        (ViewMode::List, "List", "Ctrl+Shift+5"),
        (ViewMode::Details, "Details", "Ctrl+Shift+6"),
        (ViewMode::Tiles, "Tiles", "Ctrl+Shift+7"),
        (ViewMode::Content, "Content", "Ctrl+Shift+8"),
    ];

    /// The picture of this layout in the View menu.
    pub fn icon(self) -> ui_common::ViewIcon {
        use ui_common::ViewIcon as V;
        match self {
            ViewMode::ExtraLarge => V::ExtraLarge,
            ViewMode::Large => V::Large,
            ViewMode::Medium => V::Medium,
            ViewMode::Small => V::Small,
            ViewMode::List => V::List,
            ViewMode::Details => V::Details,
            ViewMode::Tiles => V::Tiles,
            ViewMode::Content => V::Content,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ViewMode::ExtraLarge => "extralarge",
            ViewMode::Large => "icons",
            ViewMode::Medium => "medium",
            ViewMode::Small => "small",
            ViewMode::List => "list",
            ViewMode::Details => "details",
            ViewMode::Tiles => "tiles",
            ViewMode::Content => "content",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().map(|a| a.0).find(|m| m.name() == s)
    }

    /// Steps to the next bigger (`up = true`) or smaller (`up = false`) view, as Ctrl+mouse wheel
    /// does in Explorer.
    pub fn step_wheel(self, up: bool) -> Self {
        let i = Self::ALL.iter().position(|(m, _, _)| *m == self).unwrap_or(5);
        let next = if up { i.saturating_sub(1) } else { (i + 1).min(Self::ALL.len() - 1) };
        Self::ALL[next].0
    }
}

pub enum IconState {
    Pending,
    Ready(egui::TextureHandle),
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum OptionsTab {
    #[default]
    General,
    View,
    Search,
}

enum Dialog {
    MapDrive(MapDrive),
    ConfirmPurge(Vec<Entry>),
    AddGalleryFolder(String),
    InUse(in_use::InUseDialog),
    Origin(origin::OriginDialog),
}

/// A name being edited in place in the file list (F2, New folder, New ▸ type), as Explorer
/// does. `others`: more selected items, renamed together as "text (1)", "text (2)", …
pub struct InlineRename {
    /// The folder the items are in (the user may navigate away before it is committed).
    pub dir: PathBuf,
    pub original: String,
    pub others: Vec<String>,
    pub text: String,
    pub error: Option<&'static str>,
    /// The field has been focused and its stem selected.
    pub opened: bool,
    /// Set by the field: `Some(true)` to commit, `Some(false)` to cancel.
    pub outcome: Option<bool>,
}

pub struct MapDrive {
    pub letters: Vec<char>,
    pub letter: char,
    pub path: String,
    pub persistent: bool,
}

/// Said instead of changing something in an archive shown like a folder.
const ARCHIVE_READ_ONLY: &str = "Archives can only be read here. Extract the files first to change them.";

/// How many closed tabs Ctrl+Shift+T can bring back.
const MAX_CLOSED_TABS: usize = 20;

/// A tab that is not on screen: just enough to bring it back (the listing is re-read, which
/// takes milliseconds, rather than kept in memory).
pub struct TabSnap {
    pub cur: PathBuf,
    history: History,
    selected: HashSet<String>,
    filter: String,
    search_filters: explorer_core::SearchFilters,
    sort: SortKey,
    ascending: bool,
}

/// What the cached sorted view was computed from; recomputed only when this changes, so a
/// 100 000-item folder is not re-sorted every frame.
#[derive(PartialEq, Clone)]
struct ViewKey {
    version: u64,
    filter: String,
    search_filters: explorer_core::SearchFilters,
    header_filters: explorer_core::HeaderFilters,
    sort: SortKey,
    ascending: bool,
    show_hidden: bool,
    group: (explorer_core::GroupBy, bool),
    /// On the Home page: whether its Recent files are shown.
    recent_shown: Option<bool>,
}

struct App {
    ctx: egui::Context,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,

    cur: PathBuf,
    history: History,
    entries: Vec<Entry>,
    /// Bumped whenever `entries` changes.
    version: u64,
    generation: u64,
    cancel: Arc<AtomicBool>,
    watch_cancel: Arc<AtomicBool>,
    /// A change was seen at this time; refresh once things settle (debounce bursts).
    changed_at: Option<Instant>,
    keyboard: keys::Keyboard,
    loading: bool,
    /// On refresh, keep showing the old listing until the first new batch arrives (no flicker).
    replace_on_next_batch: bool,
    list_error: Option<String>,
    list_time: Option<Duration>,
    pub search_backend: Option<&'static str>,

    view: Vec<usize>,
    view_key: Option<ViewKey>,
    filter: String,
    sort: SortKey,
    ascending: bool,
    show_hidden: bool,
    pub show_extensions: bool,
    /// Optional Details columns (right-click the header to choose).
    pub col_created: bool,
    pub col_attrs: bool,
    pub pane: pane::Pane,
    pub pane_width: f32,
    pub header_filters: explorer_core::HeaderFilters,
    pub active_filter_popup: Option<(explorer_core::FilterColumn, egui::Pos2)>,
    pub choose_columns_open: bool,
    pub choose_columns_search: String,
    pub choose_columns_selected: Vec<explorer_core::Prop>,
    pub gallery_row_height: f32,
    pub editing_prop: Option<pane::PropEditState>,
    /// Whether the property store of this path accepts writes (asked once per file).
    pub prop_write_ok: Option<(PathBuf, bool)>,
    pub group_by: explorer_core::GroupBy,
    /// Show hidden + system ("protected operating system") files too.
    pub show_protected: bool,
    pub item_checkboxes: bool,
    pub compact: bool,
    pub group_ascending: bool,
    /// Groups of `view` when grouping is on (empty otherwise).
    pub groups: Vec<explorer_core::Group>,
    pub persist: settings::Persist,
    pub undo_stack: Vec<undo::Undoable>,
    pub drag: Option<dnd::Drag>,
    pub drag_hover: dnd::HoverTimer,
    /// Drag-hover target seen during the current frame (`tab_bar` / `sidebar`).
    pub frame_hover: Option<(dnd::HoverTarget, Option<PathBuf>)>,
    /// Folder under the pointer during a drag (set while drawing each frame).
    pub drop_target: Option<PathBuf>,
    /// The folder of the tab the pointer is over during a drag.
    pub tab_drop: Option<PathBuf>,
    release_pointer: bool,
    /// The window as an OLE drop target: files dragged in from other programs (Windows).
    pub drop_host: Option<explorer_sys::DropHost>,
    /// The pointer position was last supplied from such a drag (so it can be taken away again).
    ext_pointer: bool,
    /// The file list's area last frame; the pointer over it means "into this folder" for a drag
    /// from another program.
    pub list_rect: Option<egui::Rect>,
    pub redo_stack: Vec<undo::Undoable>,
    preview: Option<(PathBuf, pane::PreviewState)>,
    /// Quick look (Space) is open.
    pub quick: bool,

    /// Selected names (names survive refreshes; indices don't).
    selected: HashSet<String>,
    /// Keyboard cursor and shift-range anchor, as positions in `view`; found again by name from
    /// `focus` whenever `view` changes.
    cursor: Option<usize>,
    anchor: Option<usize>,
    focus: focus::Focus,
    scroll_to: Option<usize>,
    /// The recent files on the screen, while the Home page is open.
    home_seen: home::Seen,
    /// Select this name once it shows up (new folder, folder we came up from).
    pending_select: Option<String>,
    /// Start renaming `pending_select` once it is selected (a new file from New ▸).
    pending_rename: bool,
    pub renaming: Option<InlineRename>,
    /// File types for the command bar's New menu, read when it first opens.
    pub new_items: Option<Vec<explorer_sys::NewItem>>,
    /// Whether the clipboard holds something to paste, and when that was last checked.
    paste_ready: (bool, Option<Instant>),
    type_ahead: (String, Instant),

    address_edit: Option<String>,
    pub address_select_all: bool,
    focus_search: bool,
    pub search_filters: explorer_core::SearchFilters,
    /// Query of the running/finished search through subfolders; `None` = normal listing.
    pub deep_search: Option<String>,
    pub needs_sign_in: bool,
    prompted: HashSet<PathBuf>,
    dialog: Option<Dialog>,
    status: Option<String>,
    ops_running: usize,

    pub icons: HashMap<IconKey, IconState>,
    pub view_mode: ViewMode,
    /// Thumbnails for the Icons view, per file; cleared when leaving a folder.
    pub thumbs: HashMap<PathBuf, IconState>,
    pub thumb_wanted: Vec<PathBuf>,
    thumb_tx: Option<Sender<(PathBuf, u32)>>,
    /// Property-system columns shown in Details.
    pub prop_cols: Vec<explorer_core::Prop>,
    /// Per file: `Prop::ALL` values, `None` while loading.
    pub props: HashMap<PathBuf, Option<Vec<String>>>,
    /// Where files came from, as far as somebody asked.
    pub origins: origin::Origins,
    pub props_wanted: Vec<PathBuf>,
    props_tx: Option<Sender<PathBuf>>,
    /// Size the cached thumbnails were made at.
    thumb_px: u32,
    icon_tx: Option<Sender<IconKey>>,
    drives: Vec<Drive>,
    /// Phones and cameras under This PC, for the navigation pane.
    pub devices: Vec<explorer_sys::ShellDevice>,
    places: Vec<(&'static str, PathBuf)>,
    pub onedrive: Vec<(String, PathBuf)>,
    pub has_wsl: bool,
    utc_offset: i64,
    started: Instant,
    timing_logged: bool,
    was_focused: bool,
    title: String,
    /// Main window handle (Windows), for the shell's menus and dialogs; 0 if unknown.
    pub hwnd: isize,
    /// Display names of shell items seen in listings, for breadcrumbs and tab titles.
    pub shell_labels: HashMap<PathBuf, String>,
    /// All tabs; the active one's slot is stale while it is shown (its state lives in `App`).
    pub tabs: Vec<TabSnap>,
    /// Navigation tree: subfolders of each expanded folder (loaded on first expand).
    pub tree: HashMap<PathBuf, Vec<String>>,
    tree_pending: HashSet<PathBuf>,
    pub active_tab: usize,
    /// Closed tabs and where they were, newest last (Ctrl+Shift+T).
    pub closed_tabs: Vec<(usize, TabSnap)>,
    pub reveal_tree: Option<PathBuf>,
    fullscreen: bool,
    pub wheel_zoom_accum: f32,
    cut_paths: HashSet<String>,
    cut_seq: Option<u32>,
    cut_dismissed_seq: Option<u32>,
    pub nearby: nearby::Nearby,
    /// The About window (See more > About and updates), with "Check for updates".
    pub about_open: bool,
    pub updater: ui_common::Updater,
    /// The Options window (default file manager).
    pub options_open: bool,
    pub options_tab: OptionsTab,
    /// Layout of the icon view drawn last frame (None in Details), for the arrow keys.
    pub grid_nav: Option<grid::GridNav>,
    /// Options ▸ Folder views: the button waiting for "Yes" (Apply to all folders, Reset folders).
    folder_confirm: Option<FolderAction>,
    default_app: ui_common::default_app::DefaultApp,
    /// The second folder beside the main one (Ctrl+Shift+S).
    pub split: Option<split::Split>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>, settings: settings::Settings) -> Self {
        let (start, select) = start.and_then(|p| start_place(p, settings.archives_as_folders)).unwrap_or_else(|| {
            match settings.start_page {
                // Like Explorer, open on Home or This PC per settings.
                settings::StartPage::ThisPc => (PathBuf::from(explorer_core::THIS_PC), None),
                settings::StartPage::Home => (PathBuf::from(explorer_core::HOME), None),
            }
        });
        let transparent = settings.transparency && ui_common::mica::is_supported();
        ui_common::setup_with_transparency(&cc.egui_ctx, settings.theme, transparent);
        // A new set of command bar buttons in a narrow window is drawn up to once per version
        // to learn the widths (`view::command_bar`); only the last pass is shown.
        cc.egui_ctx.options_mut(|o| o.max_passes = view::BAR_VERSIONS);
        let (tx, rx) = channel();
        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            tx,
            rx,
            cur: start,
            history: History::default(),
            entries: Vec::new(),
            version: 0,
            generation: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            watch_cancel: Arc::new(AtomicBool::new(false)),
            changed_at: None,
            keyboard: Default::default(),
            loading: false,
            replace_on_next_batch: false,
            list_error: None,
            list_time: None,
            search_backend: None,
            view: Vec::new(),
            view_key: None,
            filter: String::new(),
            sort: SortKey::Name,
            ascending: true,
            show_hidden: false,
            show_extensions: true,
            col_created: false,
            col_attrs: false,
            pane: pane::Pane::None,
            pane_width: settings.pane_width,
            header_filters: explorer_core::HeaderFilters::default(),
            active_filter_popup: None,
            choose_columns_open: false,
            choose_columns_search: String::new(),
            choose_columns_selected: settings.prop_cols.clone(),
            gallery_row_height: 160.0,
            editing_prop: None,
            prop_write_ok: None,
            group_by: explorer_core::GroupBy::None,
            show_protected: false,
            item_checkboxes: false,
            compact: false,
            group_ascending: true,
            groups: Vec::new(),
            persist: settings::Persist::new(settings.clone()),
            undo_stack: Vec::new(),
            drag: None,
            drag_hover: dnd::HoverTimer::default(),
            frame_hover: None,
            drop_target: None,
            tab_drop: None,
            release_pointer: false,
            drop_host: None,
            ext_pointer: false,
            list_rect: None,
            redo_stack: Vec::new(),
            preview: None,
            quick: false,
            selected: HashSet::new(),
            cursor: None,
            anchor: None,
            focus: focus::Focus::default(),
            scroll_to: None,
            home_seen: home::Seen::default(),
            pending_select: select,
            pending_rename: false,
            renaming: None,
            new_items: None,
            paste_ready: (false, None),
            type_ahead: (String::new(), Instant::now()),
            address_edit: None,
            address_select_all: false,
            focus_search: false,
            search_filters: explorer_core::SearchFilters::default(),
            deep_search: None,
            needs_sign_in: false,
            prompted: HashSet::new(),
            dialog: None,
            status: None,
            ops_running: 0,
            icons: HashMap::new(),
            view_mode: ViewMode::Details,
            thumbs: HashMap::new(),
            thumb_wanted: Vec::new(),
            thumb_tx: None,
            prop_cols: Vec::new(),
            props: HashMap::new(),
            origins: origin::Origins::default(),
            props_wanted: Vec::new(),
            props_tx: None,
            thumb_px: 96,
            icon_tx: None,
            drives: Vec::new(),
            devices: Vec::new(),
            places: explorer_sys::known_folders(),
            onedrive: explorer_sys::onedrive_folders(),
            has_wsl: explorer_sys::has_wsl(),
            utc_offset: explorer_sys::utc_offset_secs(),
            started: Instant::now(),
            timing_logged: false,
            was_focused: true,
            title: String::new(),
            hwnd: 0,
            shell_labels: HashMap::new(),
            tabs: Vec::new(),
            tree: HashMap::new(),
            tree_pending: HashSet::new(),
            active_tab: 0,
            closed_tabs: Vec::new(),
            reveal_tree: None,
            fullscreen: false,
            wheel_zoom_accum: 0.0,
            cut_paths: HashSet::new(),
            cut_seq: None,
            cut_dismissed_seq: None,
            nearby: nearby::Nearby::new(),
            about_open: false,
            updater: ui_common::Updater::new(ui_common::AppInfo {
                name: "File Explorer",
                asset: "oxi-explorer.exe",
                version: env!("CARGO_PKG_VERSION"),
            }),
            // OXI_EXPLORER_OPTIONS=1 opens it at start, for screenshots.
            options_open: std::env::var_os("OXI_EXPLORER_OPTIONS").is_some(),
            options_tab: OptionsTab::General,
            folder_confirm: None,
            grid_nav: None,
            default_app: ui_common::default_app::DefaultApp::new(cfg!(windows).then(folder_handler)),
            split: None,
        };
        // OXI_EXPLORER_IN_USE=<file> asks about it at start, for screenshots.
        if let Some(path) = std::env::var_os("OXI_EXPLORER_IN_USE") {
            app.dialog = Some(Dialog::InUse(in_use::InUseDialog::new(vec![path.into()], &app.ctx)));
        }
        // OXI_EXPLORER_ORIGIN=<file> asks where it is from at start, for screenshots.
        if let Some(path) = std::env::var_os("OXI_EXPLORER_ORIGIN") {
            app.dialog = Some(Dialog::Origin(origin::OriginDialog::new(path.into(), &app.ctx)));
        }
        let s = app.persist.settings.clone();
        app.apply_settings(&s);
        let first = app.snapshot();
        app.tabs.push(first);
        app.start_listing(false);
        app.start_watch();
        app.start_icon_loader();
        app.load_drives();
        if let Some(p) = app.persist.settings.split.clone() {
            app.open_split(p);
        }
        // OXI_EXPLORER_QUICK=<file> opens quick look on it at start, for screenshots.
        if let Some(file) = std::env::var_os("OXI_EXPLORER_QUICK")
            && let Ok(p) = std::path::absolute(file)
            && let (Some(dir), Some(name)) = (p.parent(), p.file_name())
        {
            app.navigate(dir.to_path_buf());
            app.pending_select = Some(name.to_string_lossy().into_owned());
            app.quick = true;
        }
        app
    }

    // ---- workers -------------------------------------------------------------------------

    /// Searches `cur` and everything below it. Results keep their path relative to `cur` as
    /// the name ("sub\\file.txt"), so opening, copying and deleting them works unchanged.
    ///
    /// Searches are answered by the first backend that can handle them:
    /// 1. Everything (voidtools), for name-only queries on local NTFS/ReFS when it runs: it keeps every
    ///    file name in memory, so a whole drive answers in well under a second. No hits fall through to 2,
    ///    since Everything may exclude the folder.
    /// 2. Windows Search, exactly as Explorer's search box sends the query: the index answers (contents and
    ///    properties included) where the folder is indexed, the shell crawls it otherwise.
    /// 3. Without the shell: a walk on up to 8 threads applying the query's AQS subset (`kind:`, `date:`,
    ///    `size:`, `ext:`, `content:`, wildcards) to each item.
    ///
    /// Links/junctions are not followed (no loops).
    pub fn start_deep_search(&mut self, query: String) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.generation += 1;
        self.loading = true;
        self.list_error = None;
        self.replace_on_next_batch = false;
        self.clear_entries();
        self.selected.clear();
        self.version += 1;
        self.deep_search = Some(query.clone());
        self.search_backend = None;
        let (root, generation, cancel, tx, ctx) =
            (self.cur.clone(), self.generation, self.cancel.clone(), self.tx.clone(), self.ctx.clone());
        let offset = self.utc_offset;
        let search_contents = self.persist.settings.search_contents;
        thread::Builder::new()
            .name("search".into())
            .spawn(move || {
                let t = Instant::now();
                let mut out =
                    SearchOut { found: Vec::new(), last_send: Instant::now(), tx: &tx, ctx: &ctx, generation };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                let today = (now + offset).div_euclid(86_400);
                let q = explorer_core::Query::parse(&query, today);

                if explorer_core::archive_of(&root).is_some() {
                    let r = search_archive(&root, &q, offset, &cancel, &mut out);
                    if !cancel.load(Ordering::Relaxed) {
                        out.flush();
                        let _ = tx.send(Msg::Done(generation, r.map_err(|e| (e.to_string(), false)), t.elapsed()));
                        ctx.request_repaint();
                    }
                    return;
                }

                let mut backend = "Everything";
                let mut ev_done = false;
                if q.name_only()
                    && !q.words.iter().any(|w| w.contains(['"', '|', '<', '>', '!', ':', '\\']))
                    && explorer_sys::everything_can_scope(&root)
                {
                    let mut hits = 0usize;
                    let ev_res = explorer_sys::everything_search(&root, &q.words, &cancel, &mut |mut e| {
                        if let Ok(rel) = Path::new(&e.name).strip_prefix(&root)
                            && !rel.as_os_str().is_empty()
                        {
                            e.name = rel.to_string_lossy().into_owned();
                            out.push(e);
                            hits += 1;
                        }
                    });
                    if ev_res.is_ok() && hits > 0 {
                        ev_done = true;
                    }
                }

                if !ev_done && !cancel.load(Ordering::Relaxed) {
                    backend = "Windows Search";
                    let shell = explorer_sys::shell_search(&root, &query, &cancel, &mut |p| {
                        if let Ok(rel) = p.strip_prefix(&root)
                            && !rel.as_os_str().is_empty()
                            && let Some(mut e) = explorer_sys::stat(&p)
                        {
                            e.name = rel.to_string_lossy().into_owned();
                            out.push(e);
                        }
                    });
                    if shell.is_err() && !cancel.load(Ordering::Relaxed) {
                        backend = "walk";
                        walk_search(&root, &query, offset, search_contents, &cancel, &mut out);
                    }
                }

                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                out.flush();
                let _ = tx.send(Msg::SearchBackend(backend));
                let _ = tx.send(Msg::Done(generation, Ok(()), t.elapsed()));
                ctx.request_repaint();
            })
            .expect("spawn search thread");
    }

    pub fn end_deep_search(&mut self) {
        if self.deep_search.take().is_some() {
            self.start_listing(false);
        }
    }

    fn start_listing(&mut self, keep_old: bool) {
        self.deep_search = None;
        self.search_backend = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.generation += 1;
        self.loading = true;
        self.list_error = None;
        self.replace_on_next_batch = keep_old;
        if !keep_old {
            self.clear_entries();
            self.version += 1;
        }
        let (dir, generation, cancel, tx, ctx) =
            (self.cur.clone(), self.generation, self.cancel.clone(), self.tx.clone(), self.ctx.clone());
        let privacy_recent = self.persist.settings.privacy_recent_files;
        let hide_empty = self.persist.settings.hide_empty_drives;
        let letters_before = self.persist.settings.drive_letters_before;
        let gallery_folders = self.persist.settings.gallery_folders.clone();
        thread::Builder::new()
            .name("list".into())
            .spawn(move || {
                let t = Instant::now();
                let r = match classify(&dir) {
                    // Computers and shares are shown as folders.
                    // The NetBIOS browse list, plus what the shell's Network folder finds through
                    // Function Discovery (WSD computers, media servers, phones on the LAN).
                    Place::Network => {
                        let names = explorer_sys::network_computers();
                        let mut seen: HashSet<String> =
                            names.iter().map(|n| n.trim_start_matches('\\').to_ascii_uppercase()).collect();
                        let batch = names
                            .into_iter()
                            .map(|n| Entry {
                                name: n.trim_start_matches('\\').to_string(),
                                is_dir: true,
                                note: Some("Computer".into()),
                                ..Default::default()
                            })
                            .collect();
                        let _ = tx.send(Msg::Batch(generation, batch));
                        ctx.request_repaint();
                        let _ =
                            explorer_sys::shell_list(Path::new(explorer_core::NETWORK_CLSID), &cancel, &mut |batch| {
                                let batch: Vec<Entry> = batch
                                    .into_iter()
                                    .filter_map(|mut e| {
                                        let parsing = explorer_core::shell_parsing(Path::new(&e.name)).into_owned();
                                        // A computer: shown by name, opened as \\NAME.
                                        if let Some(host) = parsing.strip_prefix(r"\\") {
                                            if !seen.insert(host.to_ascii_uppercase()) {
                                                return None;
                                            }
                                            e.name = host.to_string();
                                            e.label = None;
                                            e.is_dir = true;
                                        }
                                        Some(e)
                                    })
                                    .collect();
                                let _ = tx.send(Msg::Batch(generation, batch));
                                ctx.request_repaint();
                            });
                        Ok(())
                    }
                    Place::Shell(_) => explorer_sys::shell_list(&dir, &cancel, &mut |batch| {
                        let _ = tx.send(Msg::Batch(generation, batch));
                        ctx.request_repaint();
                    }),
                    // Name = the `$R` data path (unique), label = original name, note = its folder.
                    Place::RecycleBin => {
                        let batch = explorer_sys::recycle_bin_items()
                            .into_iter()
                            .map(|it| Entry {
                                name: it.data.to_string_lossy().into_owned(),
                                label: it.original.file_name().map(|n| n.to_string_lossy().into_owned()),
                                note: it.original.parent().map(|p| p.to_string_lossy().into_owned()),
                                is_dir: it.is_dir,
                                size: it.size,
                                modified: it.deleted,
                                ..Default::default()
                            })
                            .collect();
                        let _ = tx.send(Msg::Batch(generation, batch));
                        Ok(())
                    }
                    // Quick access, then recently opened files (newest first), from the
                    // shortcuts Windows keeps in the Recent folder.
                    Place::Home => {
                        let batch: Vec<Entry> = if privacy_recent { recent_files(60) } else { Vec::new() };
                        let _ = tx.send(Msg::Batch(generation, batch));
                        Ok(())
                    }
                    Place::Libraries => {
                        let batch = explorer_sys::libraries()
                            .into_iter()
                            .map(|(name, folders)| Entry {
                                name: format!("{}\\{name}", explorer_core::LIBRARIES),
                                label: Some(name),
                                note: Some(format!(
                                    "Library · {} location{}",
                                    folders.len(),
                                    if folders.len() == 1 { "" } else { "s" }
                                )),
                                is_dir: true,
                                ..Default::default()
                            })
                            .collect();
                        let _ = tx.send(Msg::Batch(generation, batch));
                        Ok(())
                    }
                    // A library shows the contents of all its folders together.
                    Place::Library(name) => {
                        let folders = explorer_sys::libraries().into_iter().find(|(n, _)| *n == name).map(|l| l.1);
                        match folders {
                            None => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "No such library")),
                            Some(folders) => {
                                for f in folders {
                                    let _ = explorer_sys::list_dir(&f, &cancel, &mut |batch| {
                                        let batch = batch
                                            .into_iter()
                                            .map(|mut e| {
                                                e.label = Some(e.name.clone());
                                                e.name = f.join(&e.name).to_string_lossy().into_owned();
                                                e
                                            })
                                            .collect();
                                        let _ = tx.send(Msg::Batch(generation, batch));
                                        ctx.request_repaint();
                                    });
                                }
                                Ok(())
                            }
                        }
                    }
                    // Every picture and video in the Pictures library, newest first.
                    Place::Gallery => {
                        let roots: Vec<PathBuf> = if !gallery_folders.is_empty() {
                            gallery_folders
                        } else {
                            explorer_sys::libraries()
                                .into_iter()
                                .filter(|(n, _)| n == "Pictures")
                                .flat_map(|l| l.1)
                                .collect()
                        };
                        gallery(&roots, &cancel, &mut |batch| {
                            let _ = tx.send(Msg::Batch(generation, batch));
                            ctx.request_repaint();
                        });
                        Ok(())
                    }
                    // Known folders, then drives with their free space.
                    Place::ThisPc => {
                        let folders = explorer_sys::known_folders().into_iter().map(|(name, p)| Entry {
                            name: p.to_string_lossy().into_owned(),
                            label: Some(name.to_string()),
                            note: Some("Folder".into()),
                            is_dir: true,
                            ..Default::default()
                        });
                        let drives = explorer_sys::drives()
                            .into_iter()
                            .filter(|d| {
                                !hide_empty
                                    || d.total > 0
                                    || !matches!(
                                        d.kind,
                                        explorer_sys::DriveKind::Removable | explorer_sys::DriveKind::Optical
                                    )
                            })
                            .map(|d| Entry {
                                name: d.root.to_string_lossy().into_owned(),
                                label: Some(view::drive_label(&d, letters_before)),
                                note: Some(if d.total > 0 {
                                    format!(
                                        "{} free of {}",
                                        explorer_core::format_bytes(d.free),
                                        explorer_core::format_bytes(d.total)
                                    )
                                } else {
                                    "Drive".into()
                                }),
                                is_dir: true,
                                size: d.total,
                                ..Default::default()
                            });
                        let _ = tx.send(Msg::Batch(generation, folders.chain(drives).collect()));
                        ctx.request_repaint();
                        // Devices without a drive letter: phones and cameras (MTP), media servers,
                        // with their storage space like a drive's.
                        let devices: Vec<Entry> = explorer_sys::shell_devices()
                            .into_iter()
                            .map(|d| Entry {
                                name: d.path.to_string_lossy().into_owned(),
                                label: Some(d.label),
                                note: Some(if d.total > 0 {
                                    format!(
                                        "{} free of {}",
                                        explorer_core::format_bytes(d.free),
                                        explorer_core::format_bytes(d.total)
                                    )
                                } else {
                                    d.kind
                                }),
                                is_dir: true,
                                size: d.total,
                                ..Default::default()
                            })
                            .collect();
                        if !devices.is_empty() {
                            let _ = tx.send(Msg::Batch(generation, devices));
                        }
                        Ok(())
                    }
                    Place::Server(server) => match explorer_sys::list_shares(&server) {
                        Ok(shares) => {
                            let batch = shares
                                .into_iter()
                                .map(|s| Entry { name: s.name, is_dir: true, ..Default::default() })
                                .collect();
                            let _ = tx.send(Msg::Batch(generation, batch));
                            Ok(())
                        }
                        Err(err) if server.eq_ignore_ascii_case("wsl.localhost") => {
                            let root = PathBuf::from(format!(r"\\{server}"));
                            explorer_sys::shell_list(&root, &cancel, &mut |batch| {
                                let batch = batch
                                    .into_iter()
                                    .map(|mut e| {
                                        if !e.name.starts_with(explorer_core::SHELL)
                                            && let Some(leaf) = Path::new(&e.name).file_name()
                                        {
                                            e.name = leaf.to_string_lossy().into_owned();
                                            e.label = None;
                                        }
                                        e
                                    })
                                    .collect();
                                let _ = tx.send(Msg::Batch(generation, batch));
                                ctx.request_repaint();
                            })
                            .or(Err(err))
                        }
                        Err(err) => Err(err),
                    },
                    _ => explorer_sys::list_dir(&dir, &cancel, &mut |batch| {
                        let _ = tx.send(Msg::Batch(generation, batch));
                        ctx.request_repaint();
                    }),
                };
                let r = r.map_err(|e| (e.to_string(), explorer_sys::is_auth_error(&e)));
                let _ = tx.send(Msg::Done(generation, r, t.elapsed()));
                ctx.request_repaint();
            })
            .expect("spawn list thread");
    }

    /// Watches the current folder so changes made by other programs show up by themselves.
    fn start_watch(&mut self) {
        self.watch_cancel.store(true, Ordering::Relaxed);
        self.watch_cancel = Arc::new(AtomicBool::new(false));
        if classify(&self.cur).is_page() {
            return;
        }
        let (dir, cancel, tx, ctx) = (self.cur.clone(), self.watch_cancel.clone(), self.tx.clone(), self.ctx.clone());
        thread::Builder::new()
            .name("watch".into())
            .spawn(move || {
                // Failing to watch (e.g. some network shares) just means no auto-refresh.
                let _ = explorer_sys::watch_dir(&dir, &cancel, &mut || {
                    let _ = tx.send(Msg::Changed(dir.clone()));
                    ctx.request_repaint();
                });
            })
            .expect("spawn watch thread");
    }

    /// One thread turns icon requests into pixels, in the order rows became visible.
    fn start_icon_loader(&mut self) {
        if !cfg!(windows) {
            return; // the dev build keeps the emoji fallback
        }
        let (req_tx, req_rx) = channel::<IconKey>();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::Builder::new()
            .name("icons".into())
            .spawn(move || {
                while let Ok(key) = req_rx.recv() {
                    let img = match &key {
                        IconKey::Dir => explorer_sys::shell_icon(Path::new("folder"), true, false),
                        IconKey::Ext(e) => explorer_sys::shell_icon(Path::new(&format!("file.{e}")), false, false),
                        IconKey::File(p) => explorer_sys::shell_icon(p, false, true),
                    };
                    if tx.send(Msg::Icon(key, img)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            })
            .expect("spawn icon thread");
        self.icon_tx = Some(req_tx);

        let (thumb_tx, thumb_rx) = channel::<(PathBuf, u32)>();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::Builder::new()
            .name("thumbs".into())
            .spawn(move || {
                while let Ok((p, px)) = thumb_rx.recv() {
                    let img = explorer_sys::thumbnail(&p, px);
                    if tx.send(Msg::Thumb(p, img)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            })
            .expect("spawn thumbnail thread");
        self.thumb_tx = Some(thumb_tx);

        let (props_tx, props_rx) = channel::<PathBuf>();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::Builder::new()
            .name("props".into())
            .spawn(move || {
                while let Ok(p) = props_rx.recv() {
                    let v = explorer_sys::read_props(&p, &explorer_core::Prop::ALL);
                    if tx.send(Msg::Props(p, v)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            })
            .expect("spawn property thread");
        self.props_tx = Some(props_tx);
    }

    /// Asks for the property columns of the rows drawn this frame.
    pub fn request_props(&mut self) {
        let wanted = std::mem::take(&mut self.props_wanted);
        let Some(tx) = &self.props_tx else { return };
        for p in wanted {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.props.entry(p) {
                let _ = tx.send(slot.key().clone());
                slot.insert(None);
            }
        }
    }

    pub fn request_thumbs(&mut self) {
        let px = grid::thumb_px(self.view_mode, self.ctx.pixels_per_point());
        if px != self.thumb_px {
            self.thumbs.clear();
            self.thumb_px = px;
        }
        let wanted = std::mem::take(&mut self.thumb_wanted);
        let Some(tx) = &self.thumb_tx else { return };
        for p in wanted {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.thumbs.entry(p) {
                let _ = tx.send((slot.key().clone(), px));
                slot.insert(IconState::Pending);
            }
        }
    }

    pub fn request_icons(&mut self, keys: Vec<IconKey>) {
        let Some(tx) = &self.icon_tx else { return };
        for k in keys {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.icons.entry(k) {
                let _ = tx.send(slot.key().clone());
                slot.insert(IconState::Pending);
            }
        }
    }

    /// Lists the subfolders of `dir` for the tree, in the background.
    pub fn load_tree(&mut self, dir: PathBuf) {
        if !self.tree_pending.insert(dir.clone()) {
            return;
        }
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            let mut names = Vec::new();
            let mut labels = Vec::new();
            if matches!(classify(&dir), Place::Shell(_)) {
                // A phone's folders: named by the ID after the parent's path, shown by label.
                let prefix = format!("{}\\", dir.to_string_lossy());
                let _ = explorer_sys::shell_list(&dir, &AtomicBool::new(false), &mut |b| {
                    for e in b.into_iter().filter(|e| e.is_dir && !e.hidden) {
                        if let Some(id) = e.name.strip_prefix(&prefix) {
                            if let Some(l) = &e.label {
                                labels.push((PathBuf::from(&e.name), l.clone()));
                            }
                            names.push((id.to_string(), e.display().to_string()));
                        }
                    }
                });
                names.sort_by(|a, b| explorer_core::natural_cmp(&a.1, &b.1));
            } else {
                let _ = explorer_sys::list_dir(&dir, &AtomicBool::new(false), &mut |b| {
                    names.extend(
                        b.into_iter().filter(|e| e.is_dir && !e.hidden && !e.system).map(|e| (e.name, String::new())),
                    );
                });
                names.sort_by(|a, b| explorer_core::natural_cmp(&a.0, &b.0));
            }
            let names = names.into_iter().map(|(n, _)| n).collect();
            let _ = tx.send(Msg::Tree(dir, names, labels));
            ctx.request_repaint();
        });
    }

    fn load_drives(&self) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(Msg::Drives(explorer_sys::drives()));
            ctx.request_repaint();
            // After the drives: asking a phone for its storage takes longer.
            let _ = tx.send(Msg::Devices(explorer_sys::shell_devices()));
            ctx.request_repaint();
        });
    }

    fn run_op(&mut self, op: FileOp, sources: Vec<PathBuf>, dest: Option<PathBuf>) {
        if sources.is_empty() {
            return;
        }
        let what = match op {
            FileOp::Copy => "Copied",
            FileOp::Move => "Moved",
            FileOp::Recycle => "Moved to Recycle Bin:",
            FileOp::Delete => "Deleted",
        };
        let desc = if sources.len() == 1 {
            format!("{what} {}", sources[0].file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()))
        } else {
            format!("{what} {} items", sources.len())
        };
        self.run_recorded_op(op, sources, dest, desc);
    }

    fn drain(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Batch(g, batch) if g == self.generation => {
                    if self.replace_on_next_batch {
                        self.replace_on_next_batch = false;
                        self.clear_entries();
                    }
                    for e in &batch {
                        // Chinese, Japanese or Korean names load a font that can draw them.
                        ui_common::ensure_glyphs(&self.ctx, e.display());
                        if e.name.starts_with(explorer_core::SHELL)
                            && let Some(l) = &e.label
                        {
                            let path = PathBuf::from(&e.name);
                            // Search results in an archive have their folder in front.
                            let in_archive = explorer_core::archive_of(&path).is_some();
                            let name = l.rsplit('\\').next().filter(|_| in_archive).unwrap_or(l);
                            self.shell_labels.insert(path, name.to_owned());
                        }
                    }
                    self.entries.extend(batch);
                    self.version += 1;
                }
                Msg::Done(g, r, took) if g == self.generation => {
                    if self.replace_on_next_batch {
                        self.replace_on_next_batch = false;
                        self.clear_entries();
                        self.version += 1;
                    }
                    self.loading = false;
                    self.list_time = Some(took);
                    self.needs_sign_in = matches!(r, Err((_, true)));
                    self.list_error = r.err().map(|(e, _)| e);
                    // Like Explorer: a share that refuses the current login asks for one, once.
                    if self.needs_sign_in && self.prompted.insert(self.share_root()) {
                        self.sign_in();
                    }
                    if !self.timing_logged {
                        self.timing_logged = true;
                        if std::env::var_os("OXI_EXPLORER_TIMING").is_some() {
                            eprintln!(
                                "first listing: {} items in {took:?}, on screen after {:?}",
                                self.entries.len(),
                                self.started.elapsed()
                            );
                        }
                    }
                }
                Msg::SearchBackend(b) => self.search_backend = Some(b),
                Msg::Batch(..) | Msg::Done(..) => {}
                Msg::Connected(root, r) => match r {
                    Ok(()) => {
                        if self.share_root() == root {
                            self.refresh();
                        }
                    }
                    Err(e) => self.status = Some(format!("Could not connect to {}: {e}", root.display())),
                },
                Msg::Drives(d) => {
                    self.drives = d;
                    self.split_drives_changed();
                }
                Msg::SplitBatch(g, batch) => {
                    if let Some(s) = &mut self.split {
                        s.on_batch(g, batch);
                    }
                }
                Msg::SplitDone(g, r) => {
                    if let Some(s) = &mut self.split {
                        s.on_done(g, r);
                    }
                }
                Msg::SplitChanged(dir) => {
                    if let Some(s) = &mut self.split {
                        s.on_changed(&dir);
                    }
                }
                Msg::Devices(d) => {
                    for dev in &d {
                        ui_common::ensure_glyphs(&self.ctx, &dev.label);
                        self.shell_labels.insert(dev.path.clone(), dev.label.clone());
                    }
                    self.devices = d;
                }
                Msg::Changed(dir) if dir == self.cur && self.deep_search.is_none() => {
                    self.changed_at.get_or_insert_with(Instant::now);
                }
                Msg::Changed(_) => {}
                Msg::Thumb(p, img) => {
                    // Only keep it if we're still in that folder (thumbnails are big).
                    if self.thumbs.contains_key(&p) {
                        let state = match img {
                            Some(i) => IconState::Ready(self.ctx.load_texture(
                                format!("thumb-{}", p.display()),
                                egui::ColorImage::from_rgba_premultiplied([i.width, i.height], &i.rgba),
                                SMOOTH,
                            )),
                            None => IconState::Failed,
                        };
                        self.thumbs.insert(p, state);
                    }
                }
                Msg::Preview(p, data) => self.preview_loaded(p, data),
                Msg::Props(p, v) => {
                    if self.props.contains_key(&p) {
                        self.props.insert(p, Some(v));
                    }
                }
                Msg::Tree(dir, names, labels) => {
                    self.tree_pending.remove(&dir);
                    self.tree.insert(dir, names);
                    for (p, l) in labels {
                        ui_common::ensure_glyphs(&self.ctx, &l);
                        self.shell_labels.insert(p, l);
                    }
                }
                Msg::Icon(key, img) => {
                    let state = match img {
                        Some(i) => IconState::Ready(self.ctx.load_texture(
                            format!("icon-{key:?}"),
                            egui::ColorImage::from_rgba_unmultiplied([i.width, i.height], &i.rgba),
                            SMOOTH,
                        )),
                        None => IconState::Failed,
                    };
                    self.icons.insert(key, state);
                }
                Msg::OpDone(desc, r, after) => {
                    self.ops_running -= 1;
                    self.after_op(after);
                    self.status = Some(match r {
                        // An undo/redo step: keep the "Undo …" message.
                        Ok(true) if desc.is_empty() => {
                            self.status.take().filter(|s| s != undo::WAIT).unwrap_or_default()
                        }
                        Ok(true) => desc,
                        Ok(false) => "Cancelled".into(),
                        Err(e) => format!("Error: {e}"),
                    });
                    self.refresh();
                    self.refresh_split();
                    self.load_drives();
                }
            }
        }
    }

    // ---- navigation ----------------------------------------------------------------------

    fn navigate(&mut self, to: PathBuf) {
        if to == self.cur {
            // As Explorer: the folder's own breadcrumb leaves search results for the folder.
            if self.deep_search.is_some() {
                return self.entered_new_folder(None);
            }
            return self.refresh();
        }
        let from = std::mem::replace(&mut self.cur, to.clone());
        self.history.visit(from);
        if to.is_dir() && !classify(&to).is_page() {
            self.record_frequent_folder(to.clone());
        }
        if self.persist.settings.nav_expand_to_open {
            self.reveal_tree = Some(to);
        }
        self.entered_new_folder(None);
    }

    // ---- tabs ------------------------------------------------------------------------------

    fn snapshot(&mut self) -> TabSnap {
        TabSnap {
            cur: self.cur.clone(),
            history: std::mem::take(&mut self.history),
            selected: std::mem::take(&mut self.selected),
            filter: std::mem::take(&mut self.filter),
            search_filters: std::mem::take(&mut self.search_filters),
            sort: self.sort,
            ascending: self.ascending,
        }
    }

    fn load_tab(&mut self, t: TabSnap) {
        self.cur = t.cur;
        self.history = t.history;
        self.sort = t.sort;
        self.ascending = t.ascending;
        self.entered_new_folder(None);
        self.selected = t.selected;
        self.filter = t.filter;
        self.search_filters = t.search_filters;
    }

    pub fn switch_tab(&mut self, i: usize) {
        if i == self.active_tab || i >= self.tabs.len() {
            return;
        }
        let snap = self.snapshot();
        self.tabs[self.active_tab] = snap;
        let target = std::mem::replace(
            &mut self.tabs[i],
            TabSnap {
                cur: PathBuf::new(),
                history: History::default(),
                selected: HashSet::new(),
                filter: String::new(),
                search_filters: explorer_core::SearchFilters::default(),
                sort: SortKey::Name,
                ascending: true,
            },
        );
        self.active_tab = i;
        self.load_tab(target);
        self.tabs[i].cur = self.cur.clone();
    }

    /// Opens `path` in a new tab after the current one; `focus` switches to it.
    pub fn new_tab(&mut self, path: PathBuf, focus: bool) {
        let t = TabSnap {
            cur: path,
            history: History::default(),
            selected: HashSet::new(),
            filter: String::new(),
            search_filters: explorer_core::SearchFilters::default(),
            sort: self.sort,
            ascending: self.ascending,
        };
        let at = self.active_tab + 1;
        self.tabs.insert(at, t);
        if focus {
            // The active tab shifted nothing (inserted after it), so switching is safe.
            self.switch_tab(at);
        }
    }

    pub fn close_tab(&mut self, i: usize) {
        if let Some(tab) = self.take_tab(i) {
            self.remember_closed([(i, tab)]);
        }
    }

    /// Removes tab `i` from the bar. The last one closes the window instead.
    fn take_tab(&mut self, i: usize) -> Option<TabSnap> {
        if self.tabs.len() <= 1 {
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return None;
        }
        if i == self.active_tab {
            let next = if i + 1 < self.tabs.len() { i + 1 } else { i - 1 };
            self.switch_tab(next);
        }
        let tab = self.tabs.remove(i);
        if self.active_tab > i {
            self.active_tab -= 1;
        }
        Some(tab)
    }

    fn remember_closed(&mut self, tabs: impl IntoIterator<Item = (usize, TabSnap)>) {
        self.closed_tabs.extend(tabs);
        let over = self.closed_tabs.len().saturating_sub(MAX_CLOSED_TABS);
        self.closed_tabs.drain(..over);
    }

    /// Brings back the tab closed last, with its history, where it was.
    pub fn reopen_tab(&mut self) {
        let Some((at, tab)) = self.closed_tabs.pop() else { return };
        let at = at.min(self.tabs.len());
        self.tabs.insert(at, tab);
        if self.active_tab >= at {
            self.active_tab += 1;
        }
        self.switch_tab(at);
    }

    /// Duplicates tab `i`: creates a new tab right of `i` on the same folder and focuses it.
    pub fn duplicate_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let folder = if i == self.active_tab { self.cur.clone() } else { self.tabs[i].cur.clone() };
        let t = TabSnap {
            cur: folder,
            history: History::default(),
            selected: HashSet::new(),
            filter: String::new(),
            search_filters: explorer_core::SearchFilters::default(),
            sort: self.sort,
            ascending: self.ascending,
        };
        let at = i + 1;
        self.tabs.insert(at, t);
        if self.active_tab >= at {
            self.active_tab += 1;
        }
        self.switch_tab(at);
    }

    /// Closes all tabs other than `i`, keeping tab `i` active.
    pub fn close_other_tabs(&mut self, i: usize) {
        if i >= self.tabs.len() || self.tabs.len() <= 1 {
            return;
        }
        self.switch_tab(i);
        let tab = self.tabs.remove(i);
        // From the right, so reopening them one by one puts each back where it was.
        let others = std::mem::replace(&mut self.tabs, vec![tab]).into_iter().enumerate();
        self.active_tab = 0;
        self.remember_closed(others.map(|(n, t)| (if n < i { n } else { n + 1 }, t)).rev().collect::<Vec<_>>());
    }

    /// Closes all tabs to the right of `i`, keeping `active_tab` valid.
    pub fn close_tabs_right(&mut self, i: usize) {
        if i + 1 >= self.tabs.len() {
            return;
        }
        if self.active_tab > i {
            self.switch_tab(i);
        }
        let closed: Vec<_> = self.tabs.drain(i + 1..).enumerate().map(|(n, t)| (i + 1 + n, t)).rev().collect();
        self.remember_closed(closed);
    }

    pub fn tab_title(&self, i: usize) -> String {
        let p = if i == self.active_tab { &self.cur } else { &self.tabs[i].cur };
        self.crumbs(p).last().map_or_else(|| p.to_string_lossy().into_owned(), |(l, _)| l.clone())
    }

    /// Breadcrumbs, with display names for shell items ("Galaxy S24 › Internal storage").
    pub fn crumbs(&self, p: &Path) -> Vec<(String, PathBuf)> {
        let mut c = explorer_core::location_crumbs(p);
        for (label, path) in &mut c {
            if let Some(l) = self.shell_labels.get(path) {
                label.clone_from(l);
            }
        }
        c
    }

    fn entered_new_folder(&mut self, select: Option<String>) {
        // Leaving the folder commits a name being edited, as clicking elsewhere does.
        if let Some(r) = self.renaming.take() {
            let _ = self.finish_rename(&r);
        }
        self.clear_selection();
        self.focus = focus::Focus::default();
        self.cursor = None;
        self.anchor = None;
        self.filter.clear();
        self.search_filters.clear();
        self.header_filters.clear();
        self.active_filter_popup = None;
        self.editing_prop = None;
        self.address_edit = None;
        self.address_select_all = false;
        self.reveal_tree = None;
        self.pending_select = select;
        self.scroll_to = Some(0);
        self.changed_at = None;
        // Names for the breadcrumbs of a shell folder reached by typing or history.
        for (_, p) in explorer_core::location_crumbs(&self.cur) {
            if p.starts_with(explorer_core::SHELL)
                && !self.shell_labels.contains_key(&p)
                && let Some(n) = explorer_sys::shell_display_name(&p)
            {
                ui_common::ensure_glyphs(&self.ctx, &n);
                self.shell_labels.insert(p, n);
            }
        }
        self.thumbs.clear();
        self.thumb_wanted.clear();
        self.props.clear();
        self.start_listing(false);
        self.start_watch();
    }

    fn back(&mut self) {
        if let Some(p) = self.history.back(self.cur.clone()) {
            // Going back up to a parent selects the folder we were in.
            let child =
                (parent_path(&self.cur).as_deref() == Some(p.as_path())).then(|| self.name_in_parent(&p)).flatten();
            self.cur = p;
            self.entered_new_folder(child);
        }
    }

    /// Recent locations: several steps back or forward at once.
    pub fn jump_history(&mut self, steps: isize) {
        if let Some(p) = self.history.jump(self.cur.clone(), steps) {
            self.cur = p;
            self.entered_new_folder(None);
        }
    }

    fn forward(&mut self) {
        if let Some(p) = self.history.forward(self.cur.clone()) {
            self.cur = p;
            self.entered_new_folder(None);
        }
    }

    /// `\\server\share` for a UNC location, `\\server` for a server, else the path itself.
    pub fn share_root(&self) -> PathBuf {
        match classify(&self.cur) {
            Place::Unc { server, share } => PathBuf::from(format!(r"\\{server}\{share}")),
            Place::Server(server) => PathBuf::from(format!(r"\\{server}")),
            _ => self.cur.clone(),
        }
    }

    /// Asks Windows to sign in to the current share (its own credential dialog).
    pub fn sign_in(&mut self) {
        let root = self.share_root();
        // A server (share list) authenticates through its IPC$ share.
        let target = if matches!(classify(&self.cur), Place::Server(_)) { root.join("IPC$") } else { root.clone() };
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            let r = explorer_sys::connect(&target, true);
            let _ = tx.send(Msg::Connected(root, r));
            ctx.request_repaint();
        });
    }

    pub fn child(&self, name: &str) -> PathBuf {
        child_path(&self.cur, name)
    }

    /// The entry name the current folder has in `parent`'s listing, to select it after Up or
    /// Back: its last component, its full path where the parent names items by path (This
    /// PC, a phone's folders), the server name on the Network page.
    fn name_in_parent(&self, parent: &Path) -> Option<String> {
        match classify(&self.cur) {
            Place::Server(s) => Some(s),
            _ if classify(parent).names_are_paths()
                || (self.cur.starts_with(explorer_core::SHELL) && explorer_core::archive_of(&self.cur).is_none()) =>
            {
                Some(self.cur.to_string_lossy().into_owned())
            }
            _ => Path::new(self.cur.to_string_lossy().trim_end_matches('\\'))
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
        }
    }

    fn up(&mut self) {
        let Some(parent) = parent_path(&self.cur) else { return };
        let child = self.name_in_parent(&parent);
        let from = std::mem::replace(&mut self.cur, parent);
        self.history.visit(from);
        self.entered_new_folder(child);
    }

    fn refresh(&mut self) {
        // Folders may have been added or removed here; re-read this node of the tree too.
        if self.tree.remove(&self.cur).is_some() {
            let c = self.cur.clone();
            self.load_tree(c);
        }
        match self.deep_search.clone() {
            Some(q) => self.start_deep_search(q),
            None => self.start_listing(true),
        }
    }

    /// A page that isn't a real folder (Network, a server's shares, Recycle Bin, This PC):
    /// nothing can be created, renamed or pasted there.
    pub fn in_virtual_place(&self) -> bool {
        classify(&self.cur).is_page()
    }

    pub fn in_recycle_bin(&self) -> bool {
        classify(&self.cur) == Place::RecycleBin
    }

    fn bin_item(e: &Entry) -> explorer_sys::BinItem {
        let data = PathBuf::from(&e.name);
        let id = data.file_name().map(|n| n.to_string_lossy().replacen("$R", "$I", 1)).unwrap_or_default();
        explorer_sys::BinItem {
            original: Path::new(e.note.as_deref().unwrap_or("")).join(e.display()),
            deleted: e.modified,
            size: e.size,
            is_dir: e.is_dir,
            info: data.with_file_name(id),
            data,
        }
    }

    /// Restores the selected Recycle Bin items to where they were deleted from.
    pub fn restore_selection(&mut self) {
        let sel = self.selected_entries();
        let mut done = 0;
        for e in &sel {
            match explorer_sys::restore(&Self::bin_item(e)) {
                Ok(()) => done += 1,
                Err(err) => self.status = Some(format!("Could not restore {}: {err}", e.display())),
            }
        }
        if done > 0 {
            self.status = Some(format!("Restored {done} item(s)"));
        }
        self.refresh();
    }

    pub fn purge_selection(&mut self) {
        let sel = self.selected_entries();
        if sel.is_empty() {
            return;
        }
        self.dialog = Some(Dialog::ConfirmPurge(sel));
    }

    pub fn purge_items(&mut self, items: &[Entry]) {
        let mut done = 0;
        for e in items {
            match explorer_sys::purge(&Self::bin_item(e)) {
                Ok(()) => done += 1,
                Err(err) => self.status = Some(format!("Could not delete {}: {err}", e.display())),
            }
        }
        if done > 0 {
            self.status = Some(format!("Permanently deleted {done} item(s)"));
        }
        self.refresh();
    }

    pub fn empty_bin(&mut self) {
        if let Err(e) = explorer_sys::empty_recycle_bin(true) {
            self.status = Some(format!("Could not empty the Recycle Bin: {e}"));
        }
        if self.in_recycle_bin() {
            self.refresh();
        }
    }

    fn open_entry(&mut self, e: &Entry) {
        if self.in_recycle_bin() {
            return; // as in Explorer, items in the bin must be restored first
        }
        let path = self.child(&e.name);
        if e.is_dir {
            self.navigate(path);
        } else if let Some(folder) = self.archive_folder(&path) {
            self.navigate(folder);
        } else if path.starts_with(explorer_core::SHELL) {
            if let Err(err) = explorer_sys::shell_open(self.hwnd, &path) {
                self.status = Some(format!("Could not open {}: {err}", e.display()));
            }
        } else if let Err(err) = explorer_sys::open(&path) {
            self.status = Some(format!("Could not open {}: {err}", e.name));
        }
    }

    /// The place that shows the archive file `path` like a folder; `None` when it opens like any
    /// other file: not an archive, the setting is off, or another app (7-Zip…) opens these.
    fn archive_folder(&self, path: &Path) -> Option<PathBuf> {
        let name = path.file_name()?.to_str()?;
        let on = self.persist.settings.archives_as_folders && classify(path) != Place::RecycleBin;
        // One archive inside another is a file to the shell: it opens that itself.
        if !on || !explorer_core::is_archive_name(name) || path.starts_with(explorer_core::SHELL) {
            return None;
        }
        let ext = name.rsplit('.').next()?;
        (explorer_sys::opens_in_explorer(ext) && explorer_sys::shell_browses(path))
            .then(|| explorer_core::shell_path(&path.to_string_lossy()))
    }

    /// In a zip file or another archive shown like a folder. Files can be opened and copied out;
    /// nothing in it is changed from here.
    pub fn in_archive(&self) -> bool {
        explorer_core::archive_of(&self.cur).is_some()
    }

    /// What the address box holds when editing starts: the path, or for a phone's folders
    /// the names the breadcrumbs show ("This PC\Galaxy S24\Internal storage\DCIM"), as
    /// Explorer does. `submit_address` reads both forms back.
    pub fn address_text(&self) -> String {
        if self.in_archive() {
            return explorer_core::shell_parsing(&self.cur).into_owned();
        }
        if matches!(classify(&self.cur), Place::Shell(_)) {
            let crumbs = self.crumbs(&self.cur);
            // Only when every level has a name (raw IDs contain backslashes themselves).
            if crumbs.iter().all(|(l, _)| !l.is_empty() && !l.contains('\\')) {
                return crumbs.iter().map(|(l, _)| l.as_str()).collect::<Vec<_>>().join("\\");
            }
        }
        self.cur.to_string_lossy().into_owned()
    }

    /// The location behind a path typed with display names: "This PC\Galaxy S24\DCIM",
    /// "This PC\Windows (C:)\Users", "Control Panel\…". `None` if it isn't one, or a
    /// level isn't there.
    fn resolve_display_path(&mut self, text: &str) -> Option<PathBuf> {
        let mut parts = text.split(['\\', '/']).filter(|s| !s.is_empty());
        let root = parts.next()?;
        let mut rest: Vec<&str> = parts.collect();
        if rest.is_empty() {
            return None;
        }
        let mut cur = if root.eq_ignore_ascii_case("this pc") {
            PathBuf::from(explorer_core::THIS_PC)
        } else if root.eq_ignore_ascii_case("control panel") {
            explorer_core::shell_path(explorer_core::CONTROL_PANEL_CLSID)
        } else {
            return None;
        };
        while !rest.is_empty() {
            let seg = rest.remove(0);
            if classify(&cur) == Place::ThisPc {
                // A drive by its name or letter: the rest is an ordinary path under it.
                let drive = self.drives.iter().find(|d| {
                    let root = d.root.to_string_lossy();
                    view::drive_label(d, false).eq_ignore_ascii_case(seg)
                        || view::drive_label(d, true).eq_ignore_ascii_case(seg)
                        || root.trim_end_matches('\\').eq_ignore_ascii_case(seg.trim_end_matches('\\'))
                });
                if let Some(d) = drive {
                    return Some(rest.iter().fold(d.root.clone(), |p, s| p.join(s)));
                }
            }
            let known = self
                .shell_labels
                .iter()
                .find(|(p, l)| l.eq_ignore_ascii_case(seg) && parent_path(p).as_deref() == Some(cur.as_path()))
                .map(|(p, _)| p.clone());
            cur = match known {
                Some(p) => p,
                None => {
                    // Not seen yet: ask the shell for this level's items.
                    let folder = if classify(&cur) == Place::ThisPc {
                        PathBuf::from(explorer_core::THIS_PC_CLSID)
                    } else {
                        cur.clone()
                    };
                    let mut found = None;
                    let _ = explorer_sys::shell_list(&folder, &AtomicBool::new(false), &mut |b| {
                        for e in b {
                            if let Some(l) = &e.label {
                                if found.is_none() && l.eq_ignore_ascii_case(seg) {
                                    found = Some(PathBuf::from(&e.name));
                                }
                                if e.name.starts_with(explorer_core::SHELL) {
                                    self.shell_labels.insert(PathBuf::from(&e.name), l.clone());
                                }
                            }
                        }
                    });
                    match found {
                        // A real folder (a drive the shell lists): the rest is a plain path.
                        Some(p) if !p.starts_with(explorer_core::SHELL) => {
                            return Some(rest.iter().fold(p, |p, s| p.join(s)));
                        }
                        Some(p) => p,
                        None => return None,
                    }
                }
            };
        }
        Some(cur)
    }

    fn submit_address(&mut self, text: &str) {
        let typed = text;
        let t = text.trim().trim_matches('"');
        if t.is_empty() {
            return;
        }
        if let Some(p) = self.resolve_display_path(t) {
            return self.go_or_open(p);
        }
        let env = |k: &str| std::env::var(k).ok();
        // shell:startup, shell:sendto, …; redirected known folders come from the system.
        let lower = t.to_ascii_lowercase();
        let t = if let Some(name) = lower.strip_prefix("shell:") {
            let (name, rest) = name.split_once(['\\', '/']).map_or((name, ""), |(n, r)| (n, r));
            let known = self.places.iter().find(|(n, _)| n.eq_ignore_ascii_case(name.trim())).map(|(_, p)| p.clone());
            let base = match known {
                Some(p) => Some(p.to_string_lossy().into_owned()),
                None => explorer_core::shell_folder_template(name).map(|tpl| explorer_core::expand_env(tpl, env)),
            };
            match base {
                Some(b) if rest.is_empty() => b,
                // Keep the user's spelling of the part after the folder name.
                Some(b) => format!("{b}\\{}", &t[t.len() - rest.len()..]),
                None => {
                    self.status = Some(format!("Unknown shell folder '{name}'"));
                    return;
                }
            }
        } else {
            explorer_core::expand_env(t, env)
        };
        let t = t.as_str();
        let p = PathBuf::from(t);
        let p = if t.eq_ignore_ascii_case("network") { PathBuf::from(explorer_core::NETWORK) } else { p };
        let p = if t.eq_ignore_ascii_case("this pc") { PathBuf::from(explorer_core::THIS_PC) } else { p };
        let p = if t.eq_ignore_ascii_case("recycle bin") { PathBuf::from(explorer_core::RECYCLE_BIN) } else { p };
        // A shell parsing name as copied from elsewhere ("::{20D04FE0-…}\\?\usb#…").
        let p = if t.starts_with("::{") { explorer_core::shell_path(t) } else { p };
        // A relative path is under the current folder; a phone's folder has no paths under it.
        let p = if p.is_relative() && classify(&p) == Place::Local && !classify(&self.cur).is_page() {
            self.cur.join(p)
        } else {
            p
        };
        if matches!(classify(&p), Place::Shell(_)) {
            return self.go_or_open(p);
        }
        // `C:\a.zip` or `C:\a.zip\folder`: typed, so also when another app opens such files.
        if matches!(classify(&p), Place::Network | Place::Server(_)) || p.is_dir() {
            self.navigate(p);
        } else if let Some(folder) = archive_place(&p, self.persist.settings.archives_as_folders) {
            self.navigate(folder);
        } else if p.exists() {
            if let Err(e) = explorer_sys::open(&p) {
                self.status = Some(format!("Could not open {}: {e}", p.display()));
            }
        } else if !self.run_command(typed) {
            self.status = Some(format!("Can't find '{t}'. Check the spelling and try again."));
        }
    }

    /// "cmd", "powershell" or "code ." in the address bar runs in the folder on screen, as in
    /// Explorer. `false` if there is no such program.
    fn run_command(&mut self, text: &str) -> bool {
        if classify(&self.cur) != Place::Local {
            return false;
        }
        let Some((name, args)) = explorer_core::split_command(text) else { return false };
        // Not `exists()`: it follows links, and Store apps' links (wt.exe) can't be followed.
        let there = |p: &str| std::fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir());
        let path = std::env::var("PATH").unwrap_or_default();
        let Some(exe) = explorer_core::find_program(name, &path, there) else { return false };
        // Windows Terminal starts in its own folder unless told otherwise.
        let is_wt = args.is_empty() && exe.to_ascii_lowercase().ends_with("\\wt.exe");
        let args = if is_wt { "-d ." } else { args };
        if let Err(e) = explorer_sys::run_in(Path::new(&exe), args, &self.cur) {
            self.status = Some(format!("Could not start {name}: {e}"));
        }
        true
    }

    /// Goes into a folder (a phone's too) or opens a file.
    fn go_or_open(&mut self, p: PathBuf) {
        if matches!(classify(&p), Place::Shell(_)) {
            if explorer_sys::shell_is_folder(&p) {
                self.navigate(p);
            } else if let Err(e) = explorer_sys::shell_open(self.hwnd, &p) {
                self.status = Some(format!("Can't find '{}': {e}", p.display()));
            }
        } else if classify(&p) != Place::Local || p.is_dir() {
            self.navigate(p);
        } else if p.exists() {
            if let Err(e) = explorer_sys::open(&p) {
                self.status = Some(format!("Could not open {}: {e}", p.display()));
            }
        } else {
            self.status = Some(format!("Can't find '{}'. Check the spelling and try again.", p.display()));
        }
    }

    // ---- view & selection ----------------------------------------------------------------

    pub fn update_view(&mut self) {
        let search_active = !self.filter.trim().is_empty() || self.deep_search.is_some();
        if !search_active && !self.search_filters.is_empty() {
            self.search_filters.clear();
        }
        let key = ViewKey {
            version: self.version,
            filter: self.filter.clone(),
            search_filters: self.search_filters,
            header_filters: self.header_filters.clone(),
            sort: self.sort,
            ascending: self.ascending,
            show_hidden: self.show_hidden && !self.show_protected,
            group: (self.group_by, self.group_ascending),
            recent_shown: self.on_home_page().then(|| self.recent_shown()),
        };
        if self.view_key.as_ref() == Some(&key) {
            return;
        }
        // Search results already match the query (which may be `kind:…`, not a name).
        let searched = self.deep_search.as_deref().is_some_and(|q| q == self.filter.trim());
        self.view = explorer_core::sorted_view_with(
            &self.entries,
            if searched { "" } else { &self.filter },
            self.show_hidden,
            self.show_protected,
            self.sort,
            self.ascending,
        );
        if let SortKey::Prop(p) = self.sort {
            let ascending = self.ascending;
            let prop_strings: Vec<String> = self
                .entries
                .iter()
                .map(|e| {
                    let path = self.child(&e.name);
                    self.props
                        .get(&path)
                        .and_then(|opt| opt.as_ref())
                        .and_then(|v| {
                            let idx = explorer_core::Prop::ALL.iter().position(|&x| x == p)?;
                            v.get(idx)
                        })
                        .cloned()
                        .unwrap_or_default()
                })
                .collect();
            self.view.sort_by(|&i, &j| {
                let (a, b) = (&self.entries[i], &self.entries[j]);
                let dir_ord = b.is_dir.cmp(&a.is_dir);
                if dir_ord != std::cmp::Ordering::Equal {
                    return dir_ord;
                }
                let ord = explorer_core::cmp_prop_value(p, &prop_strings[i], &prop_strings[j])
                    .then_with(|| explorer_core::natural_cmp(a.display(), b.display()));
                if ascending { ord } else { ord.reverse() }
            });
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        if !self.header_filters.is_empty() {
            let (top_types, _) = explorer_core::folder_type_buckets(&self.entries);
            let filters = &self.header_filters;
            self.view.retain(|&i| filters.matches(&self.entries[i], now, self.utc_offset, &top_types));
        }
        if !self.search_filters.is_empty() {
            let filters = self.search_filters;
            self.view.retain(|&i| filters.matches(&self.entries[i], now, self.utc_offset));
        }
        self.groups = explorer_core::group_view(
            &self.entries,
            &mut self.view,
            self.group_by,
            self.group_ascending,
            now,
            self.utc_offset,
        );
        if let Some(shown) = key.recent_shown {
            self.view = home::view(self.entries.len(), shown);
            self.groups.clear();
            if !shown {
                self.selected.clear();
            }
        }
        self.view_key = Some(key);
        if let Some(name) = self.pending_select.clone()
            && let Some(pos) = self.view.iter().position(|&i| self.entries[i].name == name)
        {
            self.pending_select = None;
            self.select_only(pos);
            self.scroll_to = Some(pos);
            if std::mem::take(&mut self.pending_rename) {
                self.begin_rename();
            }
        }
        // Keep the cursor and the anchor on the same items after a re-sort or refresh.
        let rows = self.view.iter().map(|&i| self.entries[i].name.as_str());
        (self.cursor, self.anchor) = self.focus.find(rows, &self.selected);
    }

    /// The Home page itself, not a search started from it.
    fn on_home_page(&self) -> bool {
        self.cur.as_os_str() == explorer_core::HOME && self.filter.trim().is_empty() && self.deep_search.is_none()
    }

    /// Whether the Home page draws its Recent files.
    fn recent_shown(&self) -> bool {
        let s = &self.persist.settings;
        s.privacy_recent_files && !s.home_collapsed.contains("recent")
    }

    /// What "Select all" covers: everything listed. On the Home page only what is on the screen,
    /// because its files come from many folders and the rest may be out of sight below.
    fn selectable(&self) -> impl Iterator<Item = &String> {
        let home = self.on_home_page();
        let rows = self.view.iter().enumerate();
        rows.filter(move |(pos, _)| !home || self.home_seen.has(self.version, *pos))
            .map(move |(_, &i)| &self.entries[i].name)
    }

    pub fn select_all(&mut self) {
        self.selected = self.selectable().cloned().collect();
    }

    fn entry_at(&self, pos: usize) -> Option<&Entry> {
        self.view.get(pos).and_then(|&i| self.entries.get(i))
    }

    /// Empties the listing and the view into it together: `view` holds indices into `entries`, and
    /// a stale one (a tab switch empties the listing before the next `update_view`) would index out
    /// of range.
    fn clear_entries(&mut self) {
        self.entries.clear();
        self.view.clear();
        self.view_key = None;
    }

    fn select_only(&mut self, pos: usize) {
        self.selected.clear();
        if let Some(e) = self.entry_at(pos) {
            self.selected.insert(e.name.clone());
        }
        self.focus_on(pos);
    }

    fn focus_on(&mut self, pos: usize) {
        self.focus = focus::Focus::on(self.entry_at(pos).map(|e| e.name.clone()));
        self.cursor = Some(pos);
        self.anchor = Some(pos);
    }

    /// Nothing is selected, but the cursor stays where it was: a Shift selection goes on from there,
    /// as in Windows.
    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    /// A click on a row, with the keys held.
    pub fn click_row(&mut self, pos: usize, m: egui::Modifiers) {
        if m.shift {
            self.select_range(pos);
        } else if m.command {
            self.toggle(pos);
        } else {
            self.select_only(pos);
        }
    }

    /// A right-click on a row: the menu is for the selection if the row is in it, else for the row.
    pub fn context_row(&mut self, pos: usize) {
        if self.entry_at(pos).is_some_and(|e| !self.selected.contains(&e.name)) {
            self.select_only(pos);
        }
    }

    /// The files on the Home page come from everywhere, so none is deleted, cut, moved or dragged along
    /// without having been seen. `true` when a selected one isn't on the screen: the page scrolls
    /// to it, and the status bar tells that nothing was `done`.
    pub fn selection_out_of_sight(&mut self, done: &str) -> bool {
        if !self.on_home_page() {
            return false;
        }
        let unseen = |pos: &usize| {
            !self.home_seen.has(self.version, *pos)
                && self.entry_at(*pos).is_some_and(|e| self.selected.contains(&e.name))
        };
        let Some(pos) = (0..self.view.len()).find(unseen) else { return false };
        self.scroll_to = Some(pos);
        self.status = Some(format!("Nothing was {done}: not all the selected files are on the screen"));
        true
    }

    fn select_range(&mut self, pos: usize) {
        let a = focus::range_start(self.anchor, self.cursor, pos);
        if self.anchor.is_none() {
            let name = self.entry_at(a).map(|e| e.name.clone());
            self.focus.start(name);
            self.anchor = Some(a);
        }
        self.selected.clear();
        for p in a.min(pos)..=a.max(pos) {
            if let Some(e) = self.entry_at(p) {
                self.selected.insert(e.name.clone());
            }
        }
        let name = self.entry_at(pos).map(|e| e.name.clone());
        self.focus.move_to(name);
        self.cursor = Some(pos);
    }

    fn toggle(&mut self, pos: usize) {
        if let Some(name) = self.entry_at(pos).map(|e| e.name.clone())
            && !self.selected.remove(&name)
        {
            self.selected.insert(name);
        }
        self.focus_on(pos);
    }

    /// Selected paths in view order.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.view
            .iter()
            .filter_map(|&i| self.entries.get(i))
            .filter(|e| self.selected.contains(&e.name))
            .map(|e| self.child(&e.name))
            .collect()
    }

    pub fn selected_entries(&self) -> Vec<Entry> {
        self.view
            .iter()
            .filter_map(|&i| self.entries.get(i))
            .filter(|e| self.selected.contains(&e.name))
            .cloned()
            .collect()
    }

    // ---- commands ------------------------------------------------------------------------

    /// In a shell namespace folder (a phone) the shell does copy, paste and delete itself.
    fn in_shell_folder(&self) -> bool {
        matches!(classify(&self.cur), Place::Shell(_))
    }

    pub fn open_address_edit(&mut self) {
        self.address_edit = Some(self.address_text());
        self.address_select_all = true;
    }

    fn sync_cut_state(&mut self) {
        let seq = explorer_sys::clipboard_seq();
        if self.cut_seq == Some(seq) {
            return;
        }
        self.cut_seq = Some(seq);
        self.cut_dismissed_seq = None;
        self.cut_paths.clear();
        if let Some((files, true)) = explorer_sys::clipboard_get_files() {
            self.cut_paths.extend(files.iter().map(|p| explorer_core::path_key(p)));
        }
    }

    pub fn is_cut(&self, name: &str) -> bool {
        !self.cut_paths.is_empty() && self.cut_paths.contains(&explorer_core::path_key(&self.child(name)))
    }
    pub fn copy_selection(&mut self, cut: bool) {
        if self.in_recycle_bin() {
            return;
        }
        if cut && self.selection_out_of_sight("cut") {
            return;
        }
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        if cut && self.in_archive() {
            self.status = Some(ARCHIVE_READ_ONLY.into());
            return;
        }
        if self.in_shell_folder() || paths.iter().any(|p| p.starts_with(explorer_core::SHELL)) {
            // The shell's data object: files on a phone can then be pasted anywhere.
            if let Err(e) = explorer_sys::shell_verb(self.hwnd, &self.cur, &paths, if cut { "cut" } else { "copy" }) {
                self.status = Some(format!("Clipboard error: {e}"));
            } else {
                self.status = Some(format!("{} {} item(s)", if cut { "Cut" } else { "Copied" }, paths.len()));
                self.cut_seq = Some(explorer_sys::clipboard_seq());
                self.cut_dismissed_seq = None;
                self.cut_paths =
                    if cut { paths.iter().map(|p| explorer_core::path_key(p)).collect() } else { HashSet::new() };
            }
            return;
        }
        self.status = Some(match explorer_sys::clipboard_set_files(&paths, cut) {
            Ok(()) => {
                self.sync_cut_state();
                format!("{} {} item(s)", if cut { "Cut" } else { "Copied" }, paths.len())
            }
            Err(e) => format!("Clipboard error: {e}"),
        });
    }

    /// Copies the selected items' paths formatted for the clipboard, one quoted path per line.
    pub fn copy_as_path(&self, ctx: &egui::Context) {
        let text =
            self.selected_paths().iter().map(|p| format!("\"{}\"", p.display())).collect::<Vec<_>>().join("\r\n");
        ctx.copy_text(text);
    }

    /// Runs a shell copy, move or delete (to or from a phone) off the UI thread; the shell
    /// shows its own progress and confirmation dialogs.
    fn run_shell_op(
        &mut self,
        desc: String,
        f: impl FnOnce(isize) -> (std::io::Result<bool>, undo::After) + Send + 'static,
    ) {
        self.ops_running += 1;
        let (tx, ctx, hwnd) = (self.tx.clone(), self.ctx.clone(), self.hwnd);
        thread::Builder::new()
            .name("shell-op".into())
            .spawn(move || {
                let (r, after) = f(hwnd);
                let _ = tx.send(Msg::OpDone(desc, r, after));
                ctx.request_repaint();
            })
            .expect("spawn shell-op thread");
    }

    /// A shell copy that fills in (item, the copy made), for Ctrl+Z; `with` turns what it means
    /// for Ctrl+Z into what it means here.
    fn run_shell_copy(
        &mut self,
        desc: String,
        with: fn(undo::After) -> undo::After,
        f: impl FnOnce(isize, &mut Vec<(PathBuf, PathBuf)>) -> std::io::Result<bool> + Send + 'static,
    ) {
        self.run_shell_op(desc, move |hwnd| {
            let mut made = Vec::new();
            let since = std::time::SystemTime::now();
            let r = f(hwnd, &mut made);
            let copied = |c| undo::Copied::new(c, since);
            let after = undo::After::of(
                (!made.is_empty()).then(|| undo::Undoable::Copied(made.into_iter().map(copied).collect())),
            );
            (r, with(after))
        });
    }

    fn shell_paste(&mut self, dest: PathBuf) {
        if !explorer_sys::clipboard_has_data() {
            self.status = Some("Nothing to paste".into());
            return;
        }
        self.run_shell_copy(
            "Pasted".into(),
            |after| after,
            move |hwnd, made| explorer_sys::shell_paste(hwnd, &dest, made),
        );
    }

    pub fn paste_into(&mut self, dest: PathBuf) {
        if explorer_core::archive_of(&dest).is_some() {
            self.status = Some(ARCHIVE_READ_ONLY.into());
            return;
        }
        if matches!(classify(&dest), Place::Shell(_)) {
            // Into a phone folder: the shell's copy engine talks MTP (the folder's own Paste
            // verb does nothing there).
            return self.shell_paste(dest);
        }
        if classify(&dest).is_page() {
            return;
        }
        let Some((files, cut)) = explorer_sys::clipboard_get_files() else {
            // Not files on disk (copied from a phone, say): the shell copies any data object
            // Explorer itself could paste.
            if cfg!(windows) {
                return self.shell_paste(dest);
            }
            self.status = Some("Nothing to paste".into());
            return;
        };
        if files.is_empty() {
            return;
        }
        if cut && self.cut_dismissed_seq == Some(explorer_sys::clipboard_seq()) {
            return;
        }
        if cut {
            // A cut is used up by the paste, as in Explorer.
            let _ = explorer_sys::clipboard_set_files(&[], false);
            self.sync_cut_state();
        }
        self.run_op(if cut { FileOp::Move } else { FileOp::Copy }, files, Some(dest));
    }

    pub fn delete_selection(&mut self, permanently: bool) {
        if self.in_recycle_bin() {
            return self.purge_selection();
        }
        if self.selection_out_of_sight("deleted") {
            return;
        }
        let paths = self.selected_paths();
        if self.in_shell_folder() {
            if paths.is_empty() {
                return;
            }
            if self.in_archive() {
                self.status = Some(ARCHIVE_READ_ONLY.into());
                return;
            }
            let desc = format!("Deleted {} item(s)", paths.len());
            return self.run_shell_op(desc, move |hwnd| {
                // Gone for good from there: a copy of it made before may be the last one now.
                (explorer_sys::shell_delete(hwnd, &paths), undo::After::Lost)
            });
        }
        self.run_op(if permanently { FileOp::Delete } else { FileOp::Recycle }, paths, None);
    }

    pub fn begin_rename(&mut self) {
        if self.in_virtual_place() {
            return;
        }
        // In view order, so the numbering follows what the user sees.
        let sel: Vec<(usize, String)> = self
            .view
            .iter()
            .enumerate()
            .map(|(pos, &i)| (pos, &self.entries[i].name))
            .filter(|(_, n)| self.selected.contains(*n))
            .map(|(pos, n)| (pos, n.clone()))
            .collect();
        if let Some((pos, first)) = sel.first().cloned() {
            // In search results `name` is a relative path; only its last part is edited.
            let leaf =
                Path::new(&first).file_name().map_or_else(|| first.clone(), |n| n.to_string_lossy().into_owned());
            self.renaming = Some(InlineRename {
                dir: self.cur.clone(),
                original: first,
                others: sel[1..].iter().map(|(_, n)| n.clone()).collect(),
                text: leaf,
                error: None,
                opened: false,
                outcome: None,
            });
            self.scroll_to = Some(pos);
        }
    }

    pub fn begin_map_drive(&mut self) {
        let letters = explorer_sys::free_drive_letters();
        let Some(&letter) = letters.last() else {
            self.status = Some("No free drive letters".into());
            return;
        };
        // Pre-fill with the share being browsed, as Explorer does.
        let path = match classify(&self.cur) {
            Place::Unc { .. } => self.share_root().to_string_lossy().into_owned(),
            _ => r"\\".to_string(),
        };
        self.dialog = Some(Dialog::MapDrive(MapDrive { letters, letter, path, persistent: true }));
    }

    pub fn finish_map_drive(&mut self, m: &MapDrive) {
        let (letter, remote, persistent) = (m.letter, PathBuf::from(m.path.trim()), m.persistent);
        self.ops_running += 1;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            let r = explorer_sys::map_drive(letter, &remote, persistent, true).map(|()| true);
            let _ = tx.send(Msg::OpDone(format!("Mapped {letter}: to {}", remote.display()), r, undo::After::Keep));
            ctx.request_repaint();
        });
    }

    /// The shell's right-click menu for the selection (`for_items`) or for the folder itself.
    pub fn shell_menu(&mut self, for_items: bool, extended: bool) {
        let items = if for_items { self.selected_paths() } else { Vec::new() };
        match explorer_sys::shell_context_menu(self.hwnd, &self.cur, &items, extended) {
            Ok(explorer_sys::MenuOutcome::Host(verb)) if verb == "rename" => self.begin_rename(),
            Ok(explorer_sys::MenuOutcome::Host(_)) => {
                if let Some(p) = items.first() {
                    self.navigate(p.clone());
                }
            }
            // The shell's own "Pin to Quick access" pins in Windows Explorer; mirror it here.
            Ok(explorer_sys::MenuOutcome::Invoked(verb)) if verb == "pintohome" || verb == "unpinfromhome" => {
                for p in items.iter().filter(|p| p.is_dir()) {
                    if verb == "pintohome" { self.pin(p.clone()) } else { self.unpin(p) }
                }
                if items.is_empty() {
                    let c = self.cur.clone();
                    if verb == "pintohome" { self.pin(c) } else { self.unpin(&c) }
                }
            }
            Ok(explorer_sys::MenuOutcome::Invoked(verb)) => {
                // The shell changed something (new file, paste, delete…); the watcher sees most
                // of it, this catches the rest (e.g. drives, network).
                if !verb.is_empty() {
                    self.changed_at.get_or_insert_with(Instant::now);
                }
                self.after_menu(&verb);
            }
            Ok(explorer_sys::MenuOutcome::Dismissed) => {}
            Err(e) => self.status = Some(format!("Menu: {e}")),
        }
    }

    pub fn unmap(&mut self, letter: char) {
        self.status = Some(match explorer_sys::unmap_drive(letter) {
            Ok(()) => format!("Disconnected {letter}:"),
            Err(e) => format!("Could not disconnect {letter}: {e}"),
        });
        self.load_drives();
    }

    /// New ▸ <type>: creates "New <type>.<ext>" here and starts renaming it, as Explorer does.
    pub fn create_new_item(&mut self, item: &explorer_sys::NewItem) {
        if self.in_virtual_place() {
            return;
        }
        match explorer_sys::create_new(&self.cur, item) {
            Ok(path) => {
                self.after_op(undo::After::Lost);
                self.selected.clear();
                self.pending_select = path.file_name().map(|n| n.to_string_lossy().into_owned());
                // A new shortcut opens Windows' Create Shortcut wizard, which names it.
                self.pending_rename = !item.ext.eq_ignore_ascii_case(".lnk");
                self.refresh();
            }
            Err(e) => self.status = Some(format!("Could not create {}: {e}", item.name)),
        }
    }

    /// Paste is offered when the clipboard has files or shell items. Checked at most twice a
    /// second.
    pub fn can_paste(&mut self) -> bool {
        if self.in_archive() {
            return false;
        }
        let fresh = self.paste_ready.1.is_some_and(|t| t.elapsed() < Duration::from_millis(500));
        if !fresh {
            self.paste_ready = (explorer_sys::clipboard_has_data(), Some(Instant::now()));
        }
        self.paste_ready.0
    }

    /// Ctrl+Shift+N: creates "New folder" here and starts renaming it in place, as Explorer does.
    pub fn begin_new_folder(&mut self) {
        if self.in_virtual_place() {
            return;
        }
        let name = unique_name("New folder", &self.entries);
        let path = self.cur.join(&name);
        match std::fs::create_dir(&path) {
            Ok(()) => {
                self.push_undo(undo::Undoable::NewFolder(path));
                self.selected.clear();
                self.pending_select = Some(name);
                self.pending_rename = true;
                self.refresh();
            }
            Err(e) => self.status = Some(format!("Could not create folder: {e}")),
        }
    }

    /// Commits an in-place rename. Returns an error to show by the field (which stays open), or
    /// `None` once done.
    pub fn finish_rename(&mut self, r: &InlineRename) -> Option<&'static str> {
        let InlineRename { dir, original, others, text, .. } = r;
        // Still in the folder it was started in: select the result there.
        let here = *dir == self.cur;
        match () {
            () if !others.is_empty() => {
                let base = text.trim_end();
                if let Err(e) = validate_name(base) {
                    return Some(e);
                }
                let names: Vec<String> = std::iter::once(original).chain(others).cloned().collect();
                let items: Vec<(String, bool)> =
                    names.iter().map(|n| (n.clone(), self.entries.iter().any(|e| &e.name == n && e.is_dir))).collect();
                let new_names = explorer_core::batch_names(base, &items);
                let mut done = Vec::new();
                let mut failed = 0;
                for (old, new) in names.iter().zip(&new_names) {
                    let from = dir.join(old);
                    let to = from.with_file_name(new);
                    if to.exists() || std::fs::rename(&from, &to).is_err() {
                        failed += 1;
                    } else {
                        done.push((from, to));
                    }
                }
                if here {
                    self.selected = done
                        .iter()
                        .filter_map(|(_, to)| to.file_name().map(|n| n.to_string_lossy().into_owned()))
                        .collect();
                }
                if failed > 0 {
                    self.status = Some(format!("Renamed {}, {failed} could not be renamed", done.len()));
                }
                if !done.is_empty() {
                    self.push_undo(undo::Undoable::Renames(done));
                }
                if here {
                    self.refresh();
                }
                None
            }
            () => {
                let new = text.trim_end();
                let from = dir.join(original);
                let old_leaf = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if new == old_leaf {
                    return None;
                }
                if let Err(e) = validate_name(new) {
                    return Some(e);
                }
                let to = from.with_file_name(new);
                // std::fs::rename replaces an existing target; refuse instead (a case-only
                // change of the same item is fine).
                if to.exists() && !new.eq_ignore_ascii_case(&old_leaf) {
                    return Some("There is already an item with that name");
                }
                match std::fs::rename(&from, &to) {
                    Ok(()) => {
                        self.push_undo(undo::Undoable::Rename { from: from.clone(), to: to.clone() });
                        if here {
                            self.selected.clear();
                            let parent = Path::new(original).parent().unwrap_or(Path::new(""));
                            self.pending_select = Some(parent.join(new).to_string_lossy().into_owned());
                            self.refresh();
                        }
                    }
                    Err(e) => self.status = Some(format!("Could not rename: {e}")),
                }
                None
            }
        }
    }

    pub fn invert_selection(&mut self) {
        self.selected = self.selectable().filter(|n| !self.selected.contains(*n)).cloned().collect();
    }

    /// Ctrl+N: another window on the same folder.
    pub fn new_window(&mut self) {
        let cur = self.cur.clone();
        self.open_window(&cur);
    }

    pub fn open_window(&mut self, folder: &Path) -> bool {
        let r = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(folder).spawn());
        if let Err(e) = &r {
            self.status = Some(format!("Could not open a new window: {e}"));
        }
        r.is_ok()
    }

    /// Moves tab `from` to position `to` (dragging tabs along the bar).
    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(from);
        self.tabs.insert(to, t);
        let a = self.active_tab;
        self.active_tab = if a == from {
            to
        } else if from < a && to >= a {
            a - 1
        } else if from > a && to <= a {
            a + 1
        } else {
            a
        };
    }

    /// A tab dragged out of the bar: its folder opens in a new window and the tab closes.
    pub fn tear_off_tab(&mut self, i: usize) {
        let folder = if i == self.active_tab { self.cur.clone() } else { self.tabs[i].cur.clone() };
        // It lives on in the other window, so it is not one to reopen here.
        if self.open_window(&folder) {
            self.take_tab(i);
        }
    }

    pub fn show_properties(&mut self, path: &Path) {
        if let Err(e) = explorer_sys::properties(path) {
            self.status = Some(format!("Properties: {e}"));
        }
    }

    pub fn set_sort(&mut self, key: SortKey) {
        if self.sort == key {
            self.ascending = !self.ascending;
        } else {
            self.sort = key;
            // Names and types read best A→Z; dates and sizes newest/biggest first.
            self.ascending = match key {
                SortKey::Name | SortKey::Type | SortKey::Attributes => true,
                SortKey::Prop(p) => !p.is_numeric(),
                _ => false,
            };
        }
        if let SortKey::Prop(_) = key {
            for e in &self.entries {
                let path = self.child(&e.name);
                if !self.props.contains_key(&path) {
                    self.props_wanted.push(path);
                }
            }
            self.request_props();
        }
    }

    /// Says that the keys of this frame did nothing.
    fn ignore_keys(&mut self, inputs: &keys::Inputs) {
        self.keyboard.ignored(inputs);
        self.status = Some(keys::IGNORED.into());
    }

    /// Keyboard shortcuts that apply when no text field has focus.
    fn handle_keys(&mut self, ui: &mut egui::Ui) {
        use egui::{Key, Modifiers};
        let text_focused = ui.ctx().memory(|m| m.focused().is_some());
        let alt = Modifiers::ALT;
        let ctrl = Modifiers::COMMAND;
        let inputs = ui.input(|i| self.keyboard.read(i, explorer_sys::ctrl_v_down()));
        if inputs.new_key() && self.status.as_deref() == Some(keys::IGNORED) {
            self.status = None;
        }

        // These work everywhere, even while typing in the search box.
        let keys = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8];
        if let Some(k) = ui.input_mut(|i| keys.iter().position(|&k| i.consume_key(ctrl | Modifiers::SHIFT, k))) {
            self.view_mode = ViewMode::ALL[k].0;
        }
        // Shift first: egui matches Alt+P "logically", so it would also eat Alt+Shift+P.
        let (details_pane, preview_pane) =
            ui.input_mut(|i| (i.consume_key(alt | Modifiers::SHIFT, Key::P), i.consume_key(alt, Key::P)));
        if details_pane {
            self.toggle_pane(pane::Pane::Details);
        } else if preview_pane {
            self.toggle_pane(pane::Pane::Preview);
        }
        if ui.input_mut(|i| i.consume_key(ctrl | Modifiers::SHIFT, Key::S)) {
            self.toggle_split();
        }
        // With Shift first: a plain Ctrl+T also matches while Shift is held.
        if ui.input_mut(|i| i.consume_key(ctrl | Modifiers::SHIFT, Key::T)) {
            self.reopen_tab();
        }
        let (new_tab, close_tab, prev_tab, next_tab) = ui.input_mut(|i| {
            (
                i.consume_key(ctrl, Key::T),
                i.consume_key(ctrl, Key::W),
                i.consume_key(ctrl | Modifiers::SHIFT, Key::Tab),
                i.consume_key(ctrl, Key::Tab),
            )
        });
        if new_tab {
            let home = PathBuf::from(explorer_core::HOME);
            self.new_tab(home, true);
        }
        if close_tab {
            self.close_tab(self.active_tab);
        }
        if next_tab || prev_tab {
            let n = self.tabs.len();
            let to = if next_tab { (self.active_tab + 1) % n } else { (self.active_tab + n - 1) % n };
            self.switch_tab(to);
        }
        // With the split pane active, the keys act on its folder.
        if self.split_active() {
            return self.split_keys(ui, &inputs);
        }
        if self.split.is_some() && !self.quick {
            // Ctrl+C reaches egui as a Copy event, not a key press, also with Alt held.
            let (copy, mv) = ui.input_mut(|i| {
                let copy =
                    i.modifiers.alt && i.modifiers.command && i.events.iter().any(|e| matches!(e, egui::Event::Copy));
                (copy, i.consume_key(ctrl | alt, Key::M))
            });
            if copy || mv {
                if inputs.one_key() {
                    self.send_to_split(mv);
                } else {
                    self.ignore_keys(&inputs);
                }
                return;
            }
        }
        // Check Ctrl+Shift+E before Ctrl+E so egui's logical match doesn't trigger search focus.
        let (back, fwd, up, f5, f11, reveal, addr, find, newdir) = ui.input_mut(|i| {
            let no_mods = !i.modifiers.alt && !i.modifiers.shift;
            (
                i.consume_key(alt, Key::ArrowLeft) || i.pointer.button_pressed(egui::PointerButton::Extra1),
                i.consume_key(alt, Key::ArrowRight) || i.pointer.button_pressed(egui::PointerButton::Extra2),
                i.consume_key(alt, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::F5),
                no_mods && i.consume_key(Modifiers::NONE, Key::F11),
                i.consume_key(ctrl | Modifiers::SHIFT, Key::E),
                i.consume_key(ctrl, Key::L)
                    || i.consume_key(alt, Key::D)
                    || (no_mods && i.consume_key(Modifiers::NONE, Key::F4)),
                i.consume_key(ctrl, Key::F) || i.consume_key(ctrl, Key::E) || i.consume_key(Modifiers::NONE, Key::F3),
                i.consume_key(ctrl | Modifiers::SHIFT, Key::N),
            )
        });
        if back {
            self.back();
        }
        if fwd {
            self.forward();
        }
        if up {
            self.up();
        }
        if f5 {
            self.refresh();
            self.load_drives();
        }
        if f11 {
            self.fullscreen = !self.fullscreen;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        }
        if reveal {
            self.reveal_tree = Some(self.cur.clone());
        }
        if addr {
            self.open_address_edit();
        }
        if find {
            self.focus_search = true;
        }
        if newdir {
            self.begin_new_folder();
        }
        if text_focused {
            return;
        }
        // F6, as in Explorer, moves between panes: here, to the split pane (and back).
        if self.split.is_some() && !self.quick && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F6)) {
            self.split_switch_pane();
            return;
        }
        if inputs.paste_pressed {
            if inputs.only_paste() {
                let c = self.cur.clone();
                self.paste_into(c);
            } else {
                self.ignore_keys(&inputs);
            }
        }

        let n = self.view.len();
        let mut moved: Option<(usize, bool)> = None; // (new position, extend selection)
        let mut events = Vec::new();
        let popup_open = egui::Popup::is_any_open(ui.ctx());
        // Space opens and closes quick look, unless it is part of a name being typed ("my d…").
        let typing = !self.type_ahead.0.is_empty() && self.type_ahead.1.elapsed() < TYPE_AHEAD;
        let mut space = false;
        let on_home = self.on_home_page();
        ui.input_mut(|i| {
            if !typing && !popup_open {
                space = i.consume_key(Modifiers::NONE, Key::Space);
            }
            let shift = keys::move_shift(i);
            // In the icon views the arrows follow the grid (Left/Right too); in Details they
            // move up and down the list.
            let grid = self.grid_nav.as_ref().filter(|_| self.view_mode != ViewMode::Details && !on_home);
            for key in [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown] {
                if !i.key_pressed(key) || n == 0 || i.modifiers.alt {
                    continue;
                }
                let back = matches!(key, Key::ArrowLeft | Key::ArrowUp);
                let to = match (self.cursor.filter(|&c| c < n), grid) {
                    // Nothing focused yet: the first item (the last going back).
                    (None, _) => Some(if back { n - 1 } else { 0 }),
                    (Some(c), Some(g)) => grid::arrow_step(g, c, key),
                    (Some(c), None) => match key {
                        Key::ArrowUp => c.checked_sub(1),
                        Key::ArrowDown => Some(c + 1).filter(|&p| p < n),
                        _ => None,
                    },
                };
                if let Some(to) = to {
                    moved = Some((to, shift));
                }
            }
            for (key, step) in [(Key::PageDown, 20isize), (Key::PageUp, -20)] {
                if i.key_pressed(key) && n > 0 && !i.modifiers.alt {
                    let c = self.cursor.map_or(if step > 0 { -1 } else { n as isize }, |c| c as isize);
                    moved = Some(((c + step).clamp(0, n as isize - 1) as usize, shift));
                }
            }
            if i.key_pressed(Key::Home) && n > 0 {
                moved = Some((0, shift));
            }
            if i.key_pressed(Key::End) && n > 0 {
                moved = Some((n - 1, shift));
            }
            for (m, k, tag) in [
                (ctrl | Modifiers::SHIFT, Key::C, "copypath"),
                (Modifiers::SHIFT, Key::F10, "shellmenu"),
                (Modifiers::NONE, Key::Enter, "open"),
                (Modifiers::NONE, Key::Backspace, "back"),
                (Modifiers::NONE, Key::F2, "rename"),
                (Modifiers::SHIFT, Key::Delete, "nuke"),
                (Modifiers::NONE, Key::Delete, "delete"),
                (ctrl, Key::D, "delete"),
                (ctrl, Key::A, "all"),
                (ctrl, Key::N, "newwin"),
                (ctrl | Modifiers::SHIFT, Key::Z, "redo"),
                (ctrl, Key::Z, "undo"),
                (ctrl, Key::Y, "redo"),
                (Modifiers::ALT, Key::Enter, "props"),
                (Modifiers::NONE, Key::Escape, "none"),
            ] {
                // An open menu closes on Esc; taking the key here would leave it open.
                if k == Key::Escape && popup_open {
                    continue;
                }
                if i.consume_key(m, k) {
                    events.push(tag);
                }
            }
            // Copy/cut/paste arrive as events, not key presses, in egui.
            for ev in &i.events {
                match ev {
                    // egui also reports Ctrl+Shift+C as Copy; that one copies paths only.
                    egui::Event::Copy if !events.contains(&"copypath") => events.push("copy"),
                    egui::Event::Cut => events.push("cut"),
                    // On Windows Ctrl+V is read directly (see `ctrl_v_down`), so ignore egui's
                    // text paste there to avoid pasting twice.
                    egui::Event::Paste(_) if !cfg!(windows) => events.push("paste"),
                    egui::Event::Text(t) if space && t == " " => {}
                    egui::Event::Text(t) => {
                        let (buf, at) = &mut self.type_ahead;
                        if at.elapsed() > TYPE_AHEAD {
                            buf.clear();
                        }
                        buf.push_str(t);
                        *at = Instant::now();
                        events.push("typeahead");
                    }
                    _ => {}
                }
            }
        });
        if inputs.keep_safe(&mut events) {
            self.ignore_keys(&inputs);
        }
        if space {
            self.toggle_quick();
        }
        if self.quick {
            // Looking at a file: only keys that make sense there. Esc puts it away and keeps the
            // selection.
            if events.iter().any(|e| matches!(*e, "none" | "open")) {
                self.set_quick(false);
            }
            events.retain(|e| matches!(*e, "open" | "copy" | "copypath"));
        }
        if let Some((pos, extend)) = moved {
            if extend && !self.quick {
                self.select_range(pos)
            } else {
                self.select_only(pos)
            }
            self.scroll_to = Some(pos);
        }
        for ev in events {
            match ev {
                "open" => {
                    let sel = self.selected_entries();
                    if let [e] = sel.as_slice() {
                        self.open_entry(e);
                    } else {
                        for e in sel.iter().filter(|e| !e.is_dir) {
                            // Not `open_entry`: that goes into an archive, and the rest would be sought there.
                            let path = self.child(&e.name);
                            let r = if path.starts_with(explorer_core::SHELL) {
                                explorer_sys::shell_open(self.hwnd, &path)
                            } else {
                                explorer_sys::open(&path)
                            };
                            if let Err(err) = r {
                                self.status = Some(format!("Could not open {}: {err}", e.display()));
                            }
                        }
                    }
                }
                "back" => self.back(),
                "rename" => self.begin_rename(),
                "delete" => self.delete_selection(false),
                "nuke" => self.delete_selection(true),
                "all" => self.select_all(),
                "newwin" => self.new_window(),
                "undo" => self.undo(),
                "redo" => self.redo(),
                "props" => match self.selected_paths().as_slice() {
                    [p] => {
                        let p = p.clone();
                        self.show_properties(&p);
                    }
                    _ => {
                        let c = self.cur.clone();
                        self.show_properties(&c);
                    }
                },
                "none" => {
                    self.clear_selection();
                    if !self.cut_paths.is_empty() {
                        self.cut_paths.clear();
                        self.cut_dismissed_seq = self.cut_seq;
                    }
                }
                "copy" => self.copy_selection(false),
                "cut" => self.copy_selection(true),
                "paste" => {
                    let c = self.cur.clone();
                    self.paste_into(c);
                }
                "copypath" => self.copy_as_path(ui.ctx()),
                "shellmenu" => {
                    if cfg!(windows) {
                        self.shell_menu(!self.selected.is_empty(), false);
                    }
                }
                "typeahead" => {
                    let prefix = self.type_ahead.0.to_lowercase();
                    let start = self.cursor.map_or(0, |c| if prefix.chars().count() == 1 { c + 1 } else { c });
                    let hit = (0..n)
                        .map(|k| (start + k) % n.max(1))
                        .find(|&p| self.entry_at(p).is_some_and(|e| e.display().to_lowercase().starts_with(&prefix)));
                    if let Some(p) = hit {
                        self.select_only(p);
                        self.scroll_to = Some(p);
                    }
                }
                _ => {}
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if self.hwnd == 0
            && let Ok(h) = frame.window_handle()
            && let RawWindowHandle::Win32(w) = h.as_raw()
        {
            self.hwnd = w.hwnd.get();
            explorer_sys::set_file_op_owner(self.hwnd);
            // Replaces winit's drop handler (always "copy", no pointer position, files only).
            if cfg!(windows) {
                let wake = ui.ctx().clone();
                match explorer_sys::DropHost::register(self.hwnd, move || wake.request_repaint()) {
                    Ok(h) => self.drop_host = Some(h),
                    Err(e) => eprintln!("drop target: {e}"),
                }
            }
            ui_common::mica::apply(
                self.hwnd,
                self.persist.settings.transparency && ui_common::mica::is_supported(),
                ui.visuals().dark_mode,
            );
        }
        self.drain();
        self.sync_cut_state();
        // Coming back to the window: pick up changes made elsewhere (cheap: one listing).
        let focused = ui.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.was_focused && !self.loading {
            self.refresh();
            self.refresh_split();
        }
        self.was_focused = focused;

        if let Some(t) = self.changed_at {
            let settle = Duration::from_millis(250);
            if t.elapsed() >= settle && !self.loading {
                self.changed_at = None;
                self.refresh();
            } else {
                ui.ctx().request_repaint_after(settle);
            }
        }

        // A drop from another program finished (the shell did the copy or move): show the result.
        if self.drop_host.as_ref().is_some_and(|h| h.take_dropped()) {
            self.after_op(undo::After::Lost);
            self.refresh();
            self.refresh_split();
        }
        // A press in the split pane gives it the keyboard; a press anywhere else gives it back. One
        // on something in front of the panes (a menu, a dialog, quick look) does neither.
        let pressed = ui
            .input(|i| i.pointer.any_pressed().then(|| i.pointer.interact_pos()).flatten())
            .filter(|p| ui.ctx().layer_id_at(*p).is_none_or(|l| l.order == egui::Order::Background));
        if let (Some(p), Some(s)) = (pressed, &mut self.split)
            && let Some(r) = s.rect
        {
            s.active = r.contains(p);
        }
        // Where the shell's drop target is not available (not Windows), files dropped on the window
        // arrive as events: move within a drive, copy across drives.
        let dropped: Vec<PathBuf> = ui.input(|i| {
            i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect()
        });
        if !dropped.is_empty() {
            let mods = ui.input(|i| i.modifiers);
            let target = self.drop_target.clone().unwrap_or_else(|| self.cur.clone());
            self.drop_into(dropped, target, mods);
        }

        if self.dialog.is_none() {
            self.handle_keys(ui);
        } else {
            self.keyboard.skip();
        }
        self.update_view();

        if let Some(t) = self.tabs.get_mut(self.active_tab) {
            t.cur.clone_from(&self.cur);
        }
        // The folder's name as in the breadcrumbs: "This PC", a phone's "Internal storage",
        // not the parsing name behind it.
        let title = match self.cur.file_name() {
            Some(n) if !classify(&self.cur).is_page() => {
                if self.persist.settings.title_full_path {
                    self.cur.display().to_string()
                } else {
                    n.to_string_lossy().into_owned()
                }
            }
            _ => self.tab_title(self.active_tab),
        };
        if title != self.title {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(format!("{title} - File Explorer (oxidows)")));
            self.title = title;
        }

        let ctx = ui.ctx().clone();
        self.persist_tick(&ctx);
        self.drop_target = None;
        self.tab_drop = None;
        view::tab_bar(self, ui);
        view::toolbar(self, ui);
        view::command_bar(self, ui);
        if self.persist.settings.show_status_bar {
            view::status_bar(self, ui);
        }
        view::sidebar(self, ui);
        pane::show(self, ui);
        split::show(self, ui);
        let content = ui_common::content_frame(ui.style());
        let list = egui::CentralPanel::default().frame(content).show(ui, |ui| view::file_list(self, ui));
        self.list_rect = Some(list.response.rect);
        split::mark_main(self, ui);
        view::dialog(self, ui);
        quick::show(self, &ctx);
        nearby::show(self, ui);
        if self.about_open {
            let mut open = true;
            egui::Window::new("About")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(&ctx, |ui| self.updater.ui(ui));
            self.about_open = open;
        }
        self.options(ui.ctx());
        self.finish_drag(&ctx);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // While another program drags files over the window the system sends no mouse messages, so
        // the pointer is placed from the drag's own position (this is what lights up the folder
        // under it).
        if let Some(host) = &self.drop_host {
            if let Some((x, y)) = host.client_pos() {
                let ppp = ctx.pixels_per_point();
                raw.events.push(egui::Event::PointerMoved(egui::pos2(x as f32 / ppp, y as f32 / ppp)));
                self.ext_pointer = true;
            } else if std::mem::take(&mut self.ext_pointer) {
                raw.events.push(egui::Event::PointerGone);
            }
        }
        if std::mem::take(&mut self.release_pointer) {
            // The button went up inside the system drag loop; tell egui so it stops dragging.
            raw.events.push(egui::Event::PointerButton {
                pos: egui::Pos2::ZERO,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
            raw.events.push(egui::Event::PointerGone);
        }
        // In a text box it stays a cut, as everywhere in Windows.
        if cfg!(windows) && !ctx.text_edit_focused() {
            restore_shift_delete(ctx.input(|i| i.modifiers), &mut raw.events);
        }
    }
}

/// On Windows egui reports Shift+Delete as Cut and leaves out the key press (the old shortcut of
/// text boxes). In a file list it means "delete for good", so this puts the key press back.
/// `held` is what was down before the first event; a real cut has Ctrl down, or no key at all.
fn restore_shift_delete(mut held: egui::Modifiers, events: &mut [egui::Event]) {
    for ev in events {
        match ev {
            egui::Event::ModifiersChanged(m) => held = *m,
            egui::Event::WindowFocused(false) => held = egui::Modifiers::NONE,
            egui::Event::Cut if held.shift && !held.command => {
                *ev = egui::Event::Key {
                    key: egui::Key::Delete,
                    physical_key: None,
                    pressed: true,
                    repeat: false, // egui fills this in
                    modifiers: held,
                };
            }
            _ => {}
        }
    }
}

/// The newest `max` files in Windows' Recent folder (shortcuts to what was opened), resolved
/// to their targets; missing targets and folders are skipped.
/// Most items the Gallery collects.
const GALLERY_MAX: usize = 50_000;

fn is_gallery_media(e: &Entry) -> bool {
    matches!(
        e.extension().as_str(),
        "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "bmp"
            | "webp"
            | "tiff"
            | "tif"
            | "heic"
            | "avif"
            | "svg"
            | "mp4"
            | "mov"
            | "mkv"
            | "avi"
            | "webm"
    )
}

/// Pictures and videos under `roots` (all subfolders), named by full path.
fn gallery(roots: &[PathBuf], cancel: &AtomicBool, sink: &mut dyn FnMut(Vec<Entry>)) {
    let mut queue: std::collections::VecDeque<PathBuf> = roots.iter().cloned().collect();
    let mut count = 0;
    while let Some(dir) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) || count >= GALLERY_MAX {
            return;
        }
        let mut out = Vec::new();
        let _ = explorer_sys::list_dir(&dir, cancel, &mut |batch| {
            for mut e in batch {
                if e.is_dir {
                    if !e.link && !e.hidden {
                        queue.push_back(dir.join(&e.name));
                    }
                } else if is_gallery_media(&e) && !e.hidden {
                    e.label = Some(e.name.clone());
                    e.name = dir.join(&e.name).to_string_lossy().into_owned();
                    out.push(e);
                }
            }
        });
        count += out.len();
        if !out.is_empty() {
            sink(out);
        }
    }
}

/// Search results on their way to the UI, sent in batches at most every 100 ms.
struct SearchOut<'a> {
    found: Vec<Entry>,
    last_send: Instant,
    tx: &'a Sender<Msg>,
    ctx: &'a egui::Context,
    generation: u64,
}

impl SearchOut<'_> {
    fn push(&mut self, e: Entry) {
        self.found.push(e);
        if self.found.len() >= explorer_sys::BATCH || self.last_send.elapsed().as_millis() > 100 {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if !self.found.is_empty() {
            let _ = self.tx.send(Msg::Batch(self.generation, std::mem::take(&mut self.found)));
            self.ctx.request_repaint();
        }
        self.last_send = Instant::now();
    }
}

/// Files bigger than this aren't read for `content:`.
const CONTENT_LIMIT: u64 = 32 << 20;

/// The search without Everything or Windows Search: walks `root` using `walk_parallel`. Unreadable folders (access
/// denied) are skipped, as Explorer does.
fn walk_search(root: &Path, query: &str, offset: i64, search_contents: bool, cancel: &AtomicBool, out: &mut SearchOut) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let q = explorer_core::Query::parse(query, (now + offset).div_euclid(86_400));
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let (tx, rx) = std::sync::mpsc::channel();

    std::thread::scope(|s| {
        s.spawn(|| {
            let contains = |path: &Path, needle: &str| {
                std::fs::metadata(path).is_ok_and(|m| m.len() <= CONTENT_LIMIT)
                    && std::fs::read(path)
                        .ok()
                        .and_then(|b| explorer_core::decode_text(&b))
                        .is_some_and(|t| t.to_lowercase().contains(needle))
            };
            explorer_sys::walk_parallel(root, threads, cancel, &|rel_dir, entries| {
                for mut e in entries {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let mut matched = q.matches(&e, offset);
                    if !matched && search_contents && !q.words.is_empty() && !e.is_dir {
                        let rel_name = rel_dir.join(&e.name);
                        matched = q.words.iter().any(|needle| contains(&root.join(&rel_name), needle));
                    }
                    if matched {
                        let rel_name = rel_dir.join(&e.name);
                        if let Some(needle) = &q.content
                            && !contains(&root.join(&rel_name), needle)
                        {
                            continue;
                        }
                        e.name = rel_name.to_string_lossy().into_owned();
                        let _ = tx.send(e);
                    }
                }
            });
            drop(tx);
        });

        while let Ok(e) = rx.recv() {
            out.push(e);
            if cancel.load(Ordering::Relaxed) {
                break;
            }
        }
    });
}

/// Searches the archive folder `root` and the folders in it, by everything but file contents.
fn search_archive(
    root: &Path,
    q: &explorer_core::Query,
    offset: i64,
    cancel: &AtomicBool,
    out: &mut SearchOut,
) -> std::io::Result<()> {
    if q.content.is_some() {
        return Err(std::io::Error::other("The contents of files in an archive can't be searched"));
    }
    let mut folders = std::collections::VecDeque::from([root.to_path_buf()]);
    let mut result = Ok(());
    while let Some(dir) = folders.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let listed = explorer_sys::shell_list(&dir, cancel, &mut |batch| {
            for mut e in batch {
                if e.is_dir {
                    folders.push_back(PathBuf::from(&e.name));
                }
                if q.matches(&e, offset) {
                    // Shown with the folder it is in, as other results are.
                    if let (Some(label), Ok(folder)) = (&mut e.label, dir.strip_prefix(root))
                        && !folder.as_os_str().is_empty()
                    {
                        *label = folder.join(&*label).to_string_lossy().into_owned();
                    }
                    out.push(e);
                }
            }
        });
        // The rest is still searched, but the answer is not "nothing matches".
        if let Err(e) = listed {
            result = Err(e);
        }
    }
    result
}

fn recent_files(max: usize) -> Vec<Entry> {
    let Some(dir) = explorer_core::shell_folder_template("recent")
        .map(|t| PathBuf::from(explorer_core::expand_env(t, |k| std::env::var(k).ok())))
    else {
        return Vec::new();
    };
    let mut links: Vec<(i64, PathBuf)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|d| d.path().extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")))
        .map(|d| {
            let t = d
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            (t, d.path())
        })
        .collect();
    links.sort_by_key(|l| std::cmp::Reverse(l.0));
    let mut seen = HashSet::new();
    links
        .into_iter()
        .filter_map(|(t, lnk)| {
            let target = explorer_sys::resolve_link(&lnk)?;
            let md = std::fs::metadata(&target).ok().filter(|m| m.is_file())?;
            seen.insert(target.clone()).then(|| Entry {
                name: target.to_string_lossy().into_owned(),
                label: target.file_name().map(|n| n.to_string_lossy().into_owned()),
                note: target.parent().map(|p| p.to_string_lossy().into_owned()),
                size: md.len(),
                modified: t,
                ..Default::default()
            })
        })
        .take(max)
        .collect()
}

fn main() -> eframe::Result {
    // Sort names with Windows' own order (punctuation, accents, language) like File Explorer does.
    explorer_sys::use_windows_name_order();
    // After an in-app update: wait for the replaced exe to exit, clear its leftovers.
    ui_common::update::startup();
    // OpenGL where there is a GPU driver, wgpu (WARP) otherwise; see `ui_common::choose_renderer`.
    let (renderer, auto) = ui_common::choose_renderer();
    let r = run(renderer);
    // Only OpenGL start-up failures: an error from the app itself would fail the same way again.
    let gl_failed =
        matches!(r, Err(eframe::Error::Glutin(_) | eframe::Error::NoGlutinConfigs(..) | eframe::Error::OpenGL(_)));
    if gl_failed && auto && renderer == ui_common::Renderer::Glow {
        eprintln!("OpenGL failed ({r:?}); starting again with wgpu");
        if ui_common::relaunch_with(ui_common::Renderer::Wgpu).is_ok() {
            return Ok(());
        }
    }
    r
}

/// Default-app section texts (Options > Default file manager).
const DEFAULT_APP: ui_common::default_app::Texts = ui_common::default_app::Texts {
    what: "Win+E and opening a folder",
    builtin: "File Explorer",
    covers: "Covers Win+E, double-clicking a folder or drive (desktop, Start, Run, other apps), for your account \
             only. The taskbar, Start and the desktop stay File Explorer's.",
    needs_admin: false,
    exe: "oxi-explorer.exe",
    now_default: "Folders and Win+E now open in oxi-explorer",
    now_builtin: "Folders and Win+E open in File Explorer again",
    failed: "Could not change the default file manager",
};

fn folder_handler() -> ui_common::default_app::Handler {
    use ui_common::default_app::Handler;
    match explorer_sys::folder_handler() {
        explorer_sys::FolderHandler::BuiltIn => Handler::BuiltIn,
        explorer_sys::FolderHandler::Ours(exe) => {
            let me = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            if exe.eq_ignore_ascii_case(&me) { Handler::ThisApp } else { Handler::OtherCopy(exe) }
        }
        explorer_sys::FolderHandler::Other(exe) => Handler::Other(exe),
    }
}

fn set_default(on: bool) -> std::io::Result<()> {
    let exe = if on { Some(std::env::current_exe()?) } else { None };
    explorer_sys::set_default_file_manager(exe.as_deref())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FolderAction {
    Apply,
    Reset,
}

impl App {
    pub fn quick_access_tiles(&self) -> Vec<(PathBuf, String, bool)> {
        use explorer_core::rank_frequent_folders;
        let mut out: Vec<(PathBuf, String, bool)> = Vec::new();
        let mut seen = HashSet::new();

        // 1. The known folders (pinned by default in Windows), then the folders the user pinned.
        let known = self.places.iter().map(|(n, p)| (n.to_string(), p.clone()));
        let pinned = self.persist.settings.pinned.iter().map(|p| {
            (p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned()), p.clone())
        });
        for (label, p) in known.chain(pinned) {
            if p.is_dir() && seen.insert(settings::folder_key(&p)) {
                out.push((p, label, true));
            }
        }

        // 2. Top frequent folders (if enabled)
        if self.persist.settings.privacy_frequent_folders {
            let ranked = rank_frequent_folders(
                self.persist.settings.frequent.iter().map(|(p, &(opens, last))| (p.clone(), opens, last)),
            );
            // Frequent folders fill what is left of 12 tiles after the pinned ones.
            for p in ranked {
                if out.len() >= 12 {
                    break;
                }
                if p.is_dir() {
                    let key = settings::folder_key(&p);
                    if seen.insert(key) {
                        let label =
                            p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                        out.push((p, label, false));
                    }
                }
            }
        }
        out
    }

    pub fn favorite_items(&self) -> Vec<Entry> {
        self.persist
            .settings
            .favorites
            .iter()
            .filter_map(|p| {
                let md = std::fs::metadata(p).ok().filter(|m| m.is_file())?;
                let mod_time = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64);
                Some(Entry {
                    name: p.to_string_lossy().into_owned(),
                    label: p.file_name().map(|n| n.to_string_lossy().into_owned()),
                    note: p.parent().map(|d| d.to_string_lossy().into_owned()),
                    size: md.len(),
                    modified: mod_time,
                    ..Default::default()
                })
            })
            .collect()
    }

    /// Options ▸ Folder views, as on the View tab of Windows' Folder Options.
    fn folder_views_ui(&mut self, ui: &mut egui::Ui) {
        use settings::{FolderKind, folder_key};
        let kind = FolderKind::of(&folder_key(&self.cur), &self.places);
        let virtual_place = self.in_virtual_place();
        ui.label(egui::RichText::new("Folder views").strong());
        ui.add_space(2.0);
        ui.label(format!(
            "Each folder keeps its own view. You can apply the view of this folder (such as Details or \
             Large icons) to all folders of this type ({}).",
            kind.name()
        ));
        ui.add_space(4.0);
        match self.folder_confirm {
            None => {
                ui.horizontal(|ui| {
                    let apply = ui.add_enabled(!virtual_place, egui::Button::new("Apply to all folders"));
                    let apply = if virtual_place { apply.on_disabled_hover_text("Open a folder first") } else { apply };
                    if apply.clicked() {
                        self.folder_confirm = Some(FolderAction::Apply);
                    }
                    if ui.button("Reset folders").clicked() {
                        self.folder_confirm = Some(FolderAction::Reset);
                    }
                });
            }
            Some(action) => {
                ui.label(match action {
                    FolderAction::Apply => {
                        format!("Make all {} folders match this folder's view settings?", kind.name())
                    }
                    FolderAction::Reset => "Reset all folders to their default view settings?".to_string(),
                });
                ui.horizontal(|ui| {
                    if ui.button("Yes").clicked() {
                        let view = self.folder_view();
                        let s = &mut self.persist.settings;
                        match action {
                            FolderAction::Apply => {
                                s.apply_to_kind(kind, view, &self.places);
                                self.status = Some(format!("All {} folders now use this view", kind.name()));
                            }
                            FolderAction::Reset => {
                                s.reset_folders();
                                self.reload_folder_view();
                                self.status = Some("Folder views reset".into());
                            }
                        }
                        self.folder_confirm = None;
                    }
                    if ui.button("No").clicked() {
                        self.folder_confirm = None;
                    }
                });
            }
        }
    }

    /// Options dialog with General, View, and Search tabs.
    fn options(&mut self, ctx: &egui::Context) {
        if !self.options_open {
            return;
        }
        let mut open = true;
        let mut msg = None;
        egui::Window::new("Folder Options")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.options_tab, OptionsTab::General, "General");
                    ui.selectable_value(&mut self.options_tab, OptionsTab::View, "View");
                    ui.selectable_value(&mut self.options_tab, OptionsTab::Search, "Search");
                });
                ui.separator();
                ui.add_space(4.0);

                match self.options_tab {
                    OptionsTab::General => {
                        ui.label(egui::RichText::new("Open File Explorer to:").strong());
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut self.persist.settings.start_page, settings::StartPage::Home, "Home");
                            ui.radio_value(
                                &mut self.persist.settings.start_page,
                                settings::StartPage::ThisPc,
                                "This PC",
                            );
                        });
                        ui.add_space(8.0);

                        ui.label(egui::RichText::new("Browse folders").strong());
                        ui.radio_value(
                            &mut self.persist.settings.browse_new_window,
                            false,
                            "Open each folder in the same window",
                        );
                        ui.radio_value(
                            &mut self.persist.settings.browse_new_window,
                            true,
                            "Open each folder in its own window",
                        );
                        ui.add_space(8.0);

                        ui.label(egui::RichText::new("Click items as follows").strong());
                        ui.radio_value(
                            &mut self.persist.settings.single_click,
                            true,
                            "Single-click to open an item (point to select)",
                        );
                        ui.radio_value(
                            &mut self.persist.settings.single_click,
                            false,
                            "Double-click to open an item (single-click to select)",
                        );
                        ui.add_space(8.0);

                        ui.label(egui::RichText::new("Privacy").strong());
                        ui.checkbox(&mut self.persist.settings.privacy_recent_files, "Show recently used files");
                        ui.checkbox(
                            &mut self.persist.settings.privacy_frequent_folders,
                            "Show frequently used folders",
                        );
                        ui.add_space(2.0);
                        if ui.button("Clear File Explorer history").clicked() {
                            self.history.clear();
                            self.persist.settings.frequent.clear();
                            self.status = Some("File Explorer history cleared".into());
                        }
                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(4.0);

                        self.folder_views_ui(ui);
                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new("Default file manager").strong());
                        ui.add_space(2.0);
                        msg = self.default_app.show(ui, &DEFAULT_APP, folder_handler, set_default);
                    }
                    OptionsTab::View => {
                        ui.label(egui::RichText::new("Advanced settings:").strong());
                        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                            ui.checkbox(
                                &mut self.persist.settings.title_full_path,
                                "Display the full path in the title bar",
                            );
                            if ui.checkbox(&mut self.show_hidden, "Show hidden files, folders, and drives").changed() {
                                self.persist.settings.show_hidden = self.show_hidden;
                            }
                            ui.checkbox(&mut self.persist.settings.hide_empty_drives, "Hide empty drives");
                            let mut hide_ext = !self.show_extensions;
                            if ui.checkbox(&mut hide_ext, "Hide extensions for known file types").changed() {
                                self.show_extensions = !hide_ext;
                                self.persist.settings.show_extensions = self.show_extensions;
                            }
                            ui.checkbox(
                                &mut self.persist.settings.drive_letters_before,
                                "Show drive letters before drive names",
                            );
                            ui.checkbox(
                                &mut self.persist.settings.never_thumbnails,
                                "Always show icons, never thumbnails",
                            );
                            if ui_common::mica::is_supported() {
                                ui.checkbox(
                                    &mut self.persist.settings.transparency,
                                    "Show transparency effects in the app",
                                )
                                .on_hover_text("Takes effect after restart");
                            }
                            if ui.checkbox(&mut self.item_checkboxes, "Use check boxes to select items").changed() {
                                self.persist.settings.item_checkboxes = self.item_checkboxes;
                            }
                            ui.checkbox(&mut self.persist.settings.show_status_bar, "Show status bar");
                            ui.checkbox(
                                &mut self.persist.settings.nav_expand_to_open,
                                "Expand to open folder in navigation pane",
                            );
                            ui.checkbox(&mut self.persist.settings.show_libraries, "Show libraries in navigation pane");
                            ui.checkbox(
                                &mut self.persist.settings.archives_as_folders,
                                "Open zip files and other archives like folders",
                            )
                            .on_hover_text(
                                "Only where Windows' own Explorer opens them, not when another app such as 7-Zip does.",
                            );
                            ui.checkbox(&mut self.persist.settings.fast_file_ops, "Copy and delete many files faster")
                                .on_hover_text(
                                    "Works on several files at once on this PC's own drives. Turn off to use only \
                                     Windows' own copying and deleting.",
                                );
                        });
                        ui.add_space(8.0);
                        if ui.button("Restore defaults").clicked() {
                            self.persist.settings.title_full_path = false;
                            self.show_hidden = false;
                            self.persist.settings.show_hidden = false;
                            self.persist.settings.hide_empty_drives = true;
                            self.show_extensions = true;
                            self.persist.settings.show_extensions = true;
                            self.persist.settings.drive_letters_before = false;
                            self.persist.settings.never_thumbnails = false;
                            self.item_checkboxes = false;
                            self.persist.settings.item_checkboxes = false;
                            self.persist.settings.show_status_bar = true;
                            self.persist.settings.nav_expand_to_open = false;
                            self.persist.settings.show_libraries = true;
                            self.persist.settings.fast_file_ops = true;
                            self.persist.settings.archives_as_folders = true;
                            self.status = Some("View settings restored to defaults".into());
                        }
                    }
                    OptionsTab::Search => {
                        ui.label(egui::RichText::new("How to search").strong());
                        ui.label(
                            egui::RichText::new(
                                "• System directories and indexed locations are searched using parallel search",
                            )
                            .weak(),
                        );
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new("When searching non-indexed locations").strong());
                        ui.checkbox(
                            &mut self.persist.settings.search_contents,
                            "Always search file names and contents (this might take several minutes)",
                        );
                        ui.add_space(8.0);
                        if ui.button("Restore defaults").clicked() {
                            self.persist.settings.search_contents = false;
                            self.status = Some("Search settings restored to defaults".into());
                        }
                    }
                }
            });
        if msg.is_some() {
            self.status = msg;
        }
        self.options_open = open;
        if !open {
            self.folder_confirm = None;
        }
    }
}

/// The place that shows `p`, an archive or a folder in one, like a folder: `C:\a.zip\sub`. `None` when
/// Windows can't show it, or the setting is off.
fn archive_place(p: &Path, archives_as_folders: bool) -> Option<PathBuf> {
    let is_archive = |a: &Path| archives_as_folders && a.is_file() && explorer_sys::shell_browses(a);
    let place = explorer_core::archive_path(p, is_archive)?;
    let whole =
        explorer_core::archive_of(&place).is_some_and(|a| explorer_core::shell_path(&a.to_string_lossy()) == place);
    (whole || explorer_sys::shell_is_folder(&place)).then_some(place)
}

/// Where the path on the command line leads, and what to select there. An archive opens as if its
/// path were typed; one that can't be shown like a folder is selected in the folder it is in.
fn start_place(p: PathBuf, archives_as_folders: bool) -> Option<(PathBuf, Option<String>)> {
    let place = classify(&p);
    if p.is_dir() || !matches!(place, Place::Local | Place::Unc { .. }) {
        return Some((p, None));
    }
    // A folder of another computer may just need a sign-in first: the window says so.
    let other = matches!(place, Place::Unc { .. }).then(|| (p.clone(), None));
    archive_start(p, archives_as_folders).or(other)
}

fn archive_start(p: PathBuf, archives_as_folders: bool) -> Option<(PathBuf, Option<String>)> {
    let p = std::path::absolute(p).ok()?;
    if let Some(place) = archive_place(&p, archives_as_folders) {
        return Some((place, None));
    }
    let name = p.file_name()?.to_str()?;
    let dir = p.parent()?;
    (explorer_core::is_archive_name(name) && p.is_file()).then(|| (dir.to_path_buf(), Some(name.to_owned())))
}

fn run(renderer: ui_common::Renderer) -> eframe::Result {
    // `--set-default` / `--restore-default`: change the default file manager without a window.
    if let Some((cmd, quiet)) = ui_common::default_app::command_from_args(std::env::args().skip(1)) {
        std::process::exit(ui_common::default_app::run_command(
            "File Explorer (oxidows)",
            cmd,
            quiet,
            set_default,
            &DEFAULT_APP,
        ));
    }
    let settings = settings::Settings::load();
    let start = std::env::args_os().nth(1).map(PathBuf::from);
    let transparent = settings.transparency && ui_common::mica::is_supported();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("File Explorer (oxidows)")
        .with_icon(Arc::new(
            eframe::icon_data::from_png_bytes(ui_common::app_icon::EXPLORER_PNG).expect("embedded icon is a PNG"),
        ))
        .with_inner_size(settings.size)
        .with_maximized(settings.maximized)
        .with_min_inner_size([520.0, 320.0]);
    if transparent {
        viewport = viewport.with_transparent(true);
    }
    let options = eframe::NativeOptions {
        renderer: match renderer {
            ui_common::Renderer::Glow => eframe::Renderer::Glow,
            ui_common::Renderer::Wgpu => eframe::Renderer::Wgpu,
        },
        viewport,
        ..Default::default()
    };
    eframe::run_native("oxi-explorer", options, Box::new(|cc| Ok(Box::new(App::new(cc, start, settings)))))
}

#[cfg(test)]
mod tests {
    use super::{ViewMode, restore_shift_delete, start_place};
    use eframe::egui::{Context, Event, Key, Modifiers, RawInput};

    #[test]
    fn shift_delete_is_a_key_again_and_ctrl_x_stays_a_cut() {
        const CTRL: Modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
        let to = Event::ModifiersChanged;
        // What the file list sees: (Shift+Delete, plain Delete, Cut).
        let seen = |held: Modifiers, mut events: Vec<Event>| {
            restore_shift_delete(held, &mut events);
            let ctx = Context::default();
            ctx.begin_pass(RawInput { events, ..Default::default() });
            let seen = ctx.input_mut(|i| {
                let nuke = i.consume_key(Modifiers::SHIFT, Key::Delete);
                let delete = i.consume_key(Modifiers::NONE, Key::Delete);
                (nuke, delete, i.events.contains(&Event::Cut))
            });
            ctx.end_pass().textures_delta.clear();
            seen
        };
        let (nuke, cut) = ((true, false, false), (false, false, true));
        // Shift held since an earlier frame, and the whole chord inside one slow frame.
        assert_eq!(seen(Modifiers::SHIFT, vec![Event::Cut]), nuke);
        assert_eq!(seen(Modifiers::NONE, vec![to(Modifiers::SHIFT), Event::Cut, to(Modifiers::NONE)]), nuke);
        // Ctrl+X, also with Shift, and when Shift goes down only after it or went up before it.
        assert_eq!(seen(CTRL, vec![Event::Cut]), cut);
        assert_eq!(seen(CTRL | Modifiers::SHIFT, vec![Event::Cut]), cut);
        assert_eq!(seen(CTRL, vec![Event::Cut, to(Modifiers::SHIFT)]), cut);
        assert_eq!(seen(Modifiers::SHIFT, vec![to(CTRL), Event::Cut, to(Modifiers::NONE)]), cut);
        // The Cut key of some keyboards; Shift was released while another window had the focus.
        assert_eq!(seen(Modifiers::NONE, vec![Event::Cut]), cut);
        assert_eq!(seen(Modifiers::SHIFT, vec![Event::WindowFocused(false), Event::Cut]), cut);
    }

    /// With the setting off an archive is a file like any other, so this needs no shell.
    #[test]
    fn a_path_on_the_command_line() {
        let dir = std::env::temp_dir().join(format!("oxi-start-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder.zip")).unwrap();
        for f in ["a b.zip", "note.txt"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let start = |name: &str| start_place(dir.join(name), false);
        assert_eq!(start("folder.zip"), Some((dir.join("folder.zip"), None)));
        assert_eq!(start("a b.zip"), Some((dir.clone(), Some("a b.zip".into()))));
        // Anything else opens the start page, as before.
        assert_eq!((start("note.txt"), start("gone.zip")), (None, None));
        // A share that can't be read, or whose computer is off, is still gone to.
        #[cfg(windows)]
        for unc in
            [r"\\localhost\no-such-share", r"\\localhost\no-such-share\folder", r"\\localhost\no-such-share\a.zip"]
        {
            let unc = std::path::PathBuf::from(unc);
            assert_eq!(start_place(unc.clone(), true), Some((unc, None)));
        }
        let home = std::path::PathBuf::from(explorer_core::HOME);
        assert_eq!(start_place(home.clone(), true), Some((home, None)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wheel_steps_views_and_clamps() {
        assert_eq!(ViewMode::Small.step_wheel(true), ViewMode::Medium);
        assert_eq!(ViewMode::Medium.step_wheel(true), ViewMode::Large);
        assert_eq!(ViewMode::Large.step_wheel(true), ViewMode::ExtraLarge);
        assert_eq!(ViewMode::ExtraLarge.step_wheel(true), ViewMode::ExtraLarge);

        assert_eq!(ViewMode::ExtraLarge.step_wheel(false), ViewMode::Large);
        assert_eq!(ViewMode::Small.step_wheel(false), ViewMode::List);
        assert_eq!(ViewMode::List.step_wheel(false), ViewMode::Details);
        assert_eq!(ViewMode::Details.step_wheel(false), ViewMode::Tiles);
        assert_eq!(ViewMode::Tiles.step_wheel(false), ViewMode::Content);
        assert_eq!(ViewMode::Content.step_wheel(false), ViewMode::Content);
        assert_eq!(ViewMode::Details.step_wheel(true), ViewMode::List);
    }
}
