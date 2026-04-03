use crate::{
    audio::{AudioEngine, RodioEngine},
    capture::{
        CapturableProcess, CaptureSession, default_output_filename, list_capturable_processes,
    },
    lrc::{
        current_lyric_index, current_lyric_line, load_lrc_file, matching_lrc_path, write_lrc_file,
    },
    model::{PlaybackStatus, UiState},
};
use anyhow::Result;
use gpui::{
    App, AppContext as _, Application, AssetSource, AsyncWindowContext, Bounds, Context, Entity,
    InteractiveElement as _, IntoElement, KeyBinding, Menu, MenuItem, MouseButton, MouseUpEvent,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, SystemMenuType, VisualContext as _, WeakEntity, Window, WindowBounds,
    WindowOptions, actions, div, prelude::FluentBuilder as _, px, relative, size,
};
use gpui_component::{
    ActiveTheme as _, Colorize as _, Disableable, Icon, IconName, IconNamed, Root, Sizable,
    StyledExt as _, Theme, TitleBar,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    slider::{Slider, SliderEvent, SliderScale, SliderState},
    table::{Column, ColumnSort, Table, TableDelegate, TableEvent, TableState},
    v_flex,
};
use rfd::AsyncFileDialog;
use std::{
    borrow::Cow,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MISSING_LRC_TEXT: &str = "No lyrics file found";
const END_SNAP_EPSILON: Duration = Duration::from_millis(150);
const RETIME_LOCK_DURATION: Duration = Duration::from_millis(700);
// GPUI's logarithmic slider requires a strictly positive minimum, so we keep a
// small floor in the UI and translate the minimum bucket to true mute below.
const MIN_LOG_VOLUME: f32 = 0.005;
const MAX_VOLUME: f32 = 1.0;
// A fine step avoids a wide silent region near the left edge of the log slider.
const VOLUME_STEP: f32 = 0.0001;
const ASSETS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets");
const VOLUME_ICON_PATH: &str = "icons/volume-2.svg";

actions!(lyrsync, [Quit]);

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let path = Path::new(path);
        let resolved_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            Path::new(ASSETS_DIR).join(path)
        };

        match fs::read(resolved_path) {
            Ok(bytes) => Ok(Some(Cow::Owned(bytes))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

#[derive(Clone, Copy)]
enum AppIconName {
    Volume2,
}

impl IconNamed for AppIconName {
    fn path(self) -> SharedString {
        match self {
            Self::Volume2 => VOLUME_ICON_PATH.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureSortField {
    Name,
    BundleId,
    Pid,
    Status,
}

impl CaptureSortField {
    fn from_column_key(key: &str) -> Option<Self> {
        match key {
            "name" => Some(Self::Name),
            "bundle_id" => Some(Self::BundleId),
            "pid" => Some(Self::Pid),
            "status" => Some(Self::Status),
            _ => None,
        }
    }
}

struct CaptureTableDelegate {
    columns: Vec<Column>,
    all_processes: Vec<CapturableProcess>,
    visible_processes: Vec<CapturableProcess>,
    filter_query: String,
    sort_field: Option<CaptureSortField>,
    sort_order: ColumnSort,
}

impl CaptureTableDelegate {
    fn new() -> Self {
        Self {
            columns: vec![
                Column::new("name", "App Name").width(220.).sortable(),
                Column::new("bundle_id", "Bundle ID").width(320.).sortable(),
                Column::new("pid", "PID").width(90.).sortable(),
                Column::new("status", "Status").width(120.).sortable(),
            ],
            all_processes: Vec::new(),
            visible_processes: Vec::new(),
            filter_query: String::new(),
            sort_field: None,
            sort_order: ColumnSort::Default,
        }
    }

    fn set_processes(&mut self, processes: Vec<CapturableProcess>) {
        self.all_processes = processes;
        self.apply_view();
    }

    fn set_filter_query(&mut self, filter_query: String) {
        self.filter_query = filter_query;
        self.apply_view();
    }

    fn set_column_widths(&mut self, widths: &[Pixels]) {
        for (column, width) in self.columns.iter_mut().zip(widths.iter().copied()) {
            column.width = width;
        }
    }

    fn column_sort(&self, col_ix: usize) -> Option<ColumnSort> {
        self.columns.get(col_ix).and_then(|column| column.sort)
    }

    fn cycle_sort(sort: ColumnSort) -> ColumnSort {
        match sort {
            ColumnSort::Ascending => ColumnSort::Default,
            ColumnSort::Descending => ColumnSort::Ascending,
            ColumnSort::Default => ColumnSort::Descending,
        }
    }

    fn row_index_for_pid(&self, pid: i32) -> Option<usize> {
        self.visible_processes
            .iter()
            .position(|process| process.pid == pid)
    }

    fn process_at_row(&self, row_ix: usize) -> Option<&CapturableProcess> {
        self.visible_processes.get(row_ix)
    }

    fn apply_view(&mut self) {
        let filter_query = self.filter_query.trim().to_lowercase();
        self.visible_processes = self
            .all_processes
            .iter()
            .filter(|process| {
                filter_query.is_empty() || process.name.to_lowercase().contains(&filter_query)
            })
            .cloned()
            .collect();

        if let Some(sort_field) = self.sort_field {
            let sort_order = self.sort_order;
            self.visible_processes.sort_by(|left, right| {
                let cmp = match sort_field {
                    CaptureSortField::Name => left
                        .name
                        .to_lowercase()
                        .cmp(&right.name.to_lowercase())
                        .then_with(|| left.pid.cmp(&right.pid)),
                    CaptureSortField::BundleId => left
                        .bundle_id
                        .as_deref()
                        .unwrap_or_default()
                        .to_lowercase()
                        .cmp(
                            &right
                                .bundle_id
                                .as_deref()
                                .unwrap_or_default()
                                .to_lowercase(),
                        )
                        .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                        .then_with(|| left.pid.cmp(&right.pid)),
                    CaptureSortField::Pid => left.pid.cmp(&right.pid),
                    CaptureSortField::Status => left
                        .status_label()
                        .cmp(right.status_label())
                        .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                        .then_with(|| left.pid.cmp(&right.pid)),
                };

                match sort_order {
                    ColumnSort::Descending => cmp.reverse(),
                    _ => cmp,
                }
            });
        }
    }
}

impl TableDelegate for CaptureTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.visible_processes.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> &Column {
        &self.columns[col_ix]
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let column_name = self.columns[col_ix].name.clone();

        div()
            .id(("capture-sort-header", col_ix))
            .size_full()
            .flex()
            .items_center()
            .text_left()
            .text_color(cx.theme().foreground)
            .cursor_pointer()
            .hover(|this| this.text_color(cx.theme().foreground))
            .on_click(cx.listener(move |table, _, window, cx| {
                let next_sort = table
                    .delegate()
                    .column_sort(col_ix)
                    .map(CaptureTableDelegate::cycle_sort)
                    .unwrap_or(ColumnSort::Descending);

                table
                    .delegate_mut()
                    .perform_sort(col_ix, next_sort, window, cx);
                table.refresh(cx);
            }))
            .child(column_name)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let process = &self.visible_processes[row_ix];
        let value = match self.columns[col_ix].key.as_ref() {
            "name" => process.name.clone(),
            "bundle_id" => process.bundle_id.clone().unwrap_or_else(|| "-".to_string()),
            "pid" => process.pid.to_string(),
            "status" => process.status_label().to_string(),
            _ => String::new(),
        };

        div()
            .size_full()
            .text_left()
            .whitespace_nowrap()
            .truncate()
            .child(value)
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child("No running apps available")
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        for (ix, column) in self.columns.iter_mut().enumerate() {
            if ix == col_ix {
                column.sort = Some(sort);
            } else if column.sort.is_some() {
                column.sort = Some(ColumnSort::Default);
            }
        }

        self.sort_field = match sort {
            ColumnSort::Default => None,
            ColumnSort::Ascending | ColumnSort::Descending => {
                CaptureSortField::from_column_key(self.columns[col_ix].key.as_ref())
            }
        };
        self.sort_order = sort;
        self.apply_view();
    }
}

pub fn run() {
    Application::new().with_assets(Assets).run(|cx: &mut App| {
        gpui_component::init(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        cx.set_menus(vec![Menu {
            name: "lyrsync".into(),
            items: vec![
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Quit", Quit),
            ],
        }]);

        let bounds = Bounds::centered(None, size(px(860.0), px(680.0)), cx);
        let mut titlebar = TitleBar::title_bar_options();
        titlebar.title = Some("lyrsync".into());
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(titlebar),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| PlayerApp::new(window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .expect("failed to open main window");

        cx.activate(true);
    });
}

pub struct PlayerApp {
    audio: Option<Box<dyn AudioEngine>>,
    capture_filter_input: Entity<InputState>,
    capture_table: Entity<TableState<CaptureTableDelegate>>,
    capture_processes: Vec<CapturableProcess>,
    selected_capture_pid: Option<i32>,
    capture_session: Option<CaptureSession>,
    capture_status_text: String,
    open_file_dialog_pending: bool,
    capture_path_dialog_pending: bool,
    ui: UiState,
    progress_slider: Entity<SliderState>,
    retime_slider: Entity<SliderState>,
    volume_slider: Entity<SliderState>,
    status_text: String,
    loaded_lrc_path: Option<PathBuf>,
    current_lyric_index: Option<usize>,
    retime_locked_index: Option<usize>,
    retime_lock_until: Option<Instant>,
    volume: f32,
    playback_anchor_position: Duration,
    playback_started_at: Option<Instant>,
    seek_drag_active: bool,
    seek_started_from_end: bool,
    pending_seek_target: Option<Duration>,
    last_slider_fraction: f32,
    last_retime_fraction: f32,
    last_volume_fraction: f32,
    ignore_slider_events: bool,
    ignore_retime_slider_events: bool,
    ignore_volume_slider_events: bool,
    _subscriptions: Vec<Subscription>,
}

impl PlayerApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Theme::sync_system_appearance(Some(window), cx);
        Theme::sync_scrollbar_appearance(cx);

        let progress_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.001)
                .default_value(0.0)
        });
        let retime_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.001)
                .default_value(0.0)
        });
        let volume_slider = cx.new(|_| {
            SliderState::new()
                .min(MIN_LOG_VOLUME)
                .max(MAX_VOLUME)
                .step(VOLUME_STEP)
                .scale(SliderScale::Logarithmic)
                .default_value(MAX_VOLUME)
        });
        let capture_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter by app name"));
        let capture_table = cx.new(|cx| {
            TableState::new(CaptureTableDelegate::new(), window, cx)
                .loop_selection(false)
                .col_selectable(false)
                .col_movable(false)
                .sortable(true)
        });

        let mut this = Self {
            audio: None,
            capture_filter_input: capture_filter_input.clone(),
            capture_table: capture_table.clone(),
            capture_processes: Vec::new(),
            selected_capture_pid: None,
            capture_session: None,
            capture_status_text: String::new(),
            open_file_dialog_pending: false,
            capture_path_dialog_pending: false,
            ui: UiState::default(),
            progress_slider: progress_slider.clone(),
            retime_slider: retime_slider.clone(),
            volume_slider: volume_slider.clone(),
            status_text: String::new(),
            loaded_lrc_path: None,
            current_lyric_index: None,
            retime_locked_index: None,
            retime_lock_until: None,
            volume: MAX_VOLUME,
            playback_anchor_position: Duration::ZERO,
            playback_started_at: None,
            seek_drag_active: false,
            seek_started_from_end: false,
            pending_seek_target: None,
            last_slider_fraction: -1.0,
            last_retime_fraction: -1.0,
            last_volume_fraction: -1.0,
            ignore_slider_events: false,
            ignore_retime_slider_events: false,
            ignore_volume_slider_events: false,
            _subscriptions: Vec::new(),
        };

        match RodioEngine::new() {
            Ok(mut engine) => {
                this.volume = engine.volume().clamp(MIN_LOG_VOLUME, MAX_VOLUME);
                let _ = engine.set_volume(this.volume);
                this.audio = Some(Box::new(engine));
            }
            Err(err) => {
                this.status_text = format!("Audio engine init failed: {err}");
            }
        }

        let slider_subscription = cx.subscribe_in(
            &progress_slider,
            window,
            |this, _, event: &SliderEvent, window, cx| {
                this.on_slider_event(event, window, cx);
            },
        );
        this._subscriptions.push(slider_subscription);
        let retime_slider_subscription = cx.subscribe_in(
            &retime_slider,
            window,
            |this, _, event: &SliderEvent, window, cx| {
                this.on_retime_slider_event(event, window, cx);
            },
        );
        this._subscriptions.push(retime_slider_subscription);
        let volume_slider_subscription = cx.subscribe_in(
            &volume_slider,
            window,
            |this, _, event: &SliderEvent, _, cx| {
                this.on_volume_slider_event(event, cx);
            },
        );
        this._subscriptions.push(volume_slider_subscription);
        let capture_filter_subscription = cx.subscribe_in(
            &capture_filter_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.apply_capture_filter(input.read(cx).value().to_string(), cx);
                }
            },
        );
        this._subscriptions.push(capture_filter_subscription);
        let capture_table_subscription = cx.subscribe_in(
            &capture_table,
            window,
            |this, _, event: &TableEvent, _, cx| match event {
                TableEvent::SelectRow(row_ix) => {
                    this.select_capture_process_at_row(*row_ix, cx);
                }
                TableEvent::ColumnWidthsChanged(widths) => {
                    this.capture_table.update(cx, |table, _| {
                        table.delegate_mut().set_column_widths(widths);
                    });
                }
                _ => {}
            },
        );
        this._subscriptions.push(capture_table_subscription);
        let appearance_subscription = cx.observe_window_appearance(window, |_, window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
            Theme::sync_scrollbar_appearance(cx);
        });
        this._subscriptions.push(appearance_subscription);
        this.update_volume_slider(window, cx);
        this.refresh_capture_processes(cx);

        this
    }

    fn refresh_playback_from_clock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_retime_lock();

        let Some(track_duration) = self.ui.track.as_ref().map(|track| track.duration) else {
            return;
        };

        if self.seek_drag_active {
            self.sync_current_lyric();
            self.update_retime_slider_from_current_line(window, cx);
            return;
        }

        if matches!(self.ui.status, PlaybackStatus::Playing) {
            let clamped_position = self.current_clock_position();

            let should_finish = !track_duration.is_zero()
                && track_duration.saturating_sub(clamped_position) <= END_SNAP_EPSILON
                && self
                    .audio
                    .as_ref()
                    .map(|audio| !audio.is_playing())
                    .unwrap_or(true);

            if should_finish {
                self.ui.status = PlaybackStatus::Paused;
                self.playback_anchor_position = track_duration;
                self.playback_started_at = None;
                self.ui.position = track_duration;
            } else {
                self.ui.position = clamped_position;
                window.request_animation_frame();
            }
        }

        self.sync_current_lyric();
        self.update_slider_from_position(window, cx);
        self.update_retime_slider_from_current_line(window, cx);
    }

    fn current_clock_position(&self) -> Duration {
        let elapsed = match self.ui.status {
            PlaybackStatus::Playing => self
                .playback_started_at
                .map(|started_at| started_at.elapsed())
                .unwrap_or_default(),
            PlaybackStatus::Stopped | PlaybackStatus::Paused => Duration::ZERO,
        };

        let raw = self.playback_anchor_position.saturating_add(elapsed);
        self.clamp_to_track_duration(raw)
    }

    fn restart_playback_clock_from(&mut self, position: Duration) {
        self.playback_anchor_position = self.clamp_to_track_duration(position);
        self.playback_started_at = Some(Instant::now());
    }

    fn stop_playback_clock_at(&mut self, position: Duration) {
        self.playback_anchor_position = self.clamp_to_track_duration(position);
        self.playback_started_at = None;
    }

    fn sync_window_title(&self, window: &mut Window) {
        let title = self
            .ui
            .track
            .as_ref()
            .map(|track| format!("lyrsync - {}", track.display_name))
            .unwrap_or_else(|| "lyrsync".to_string());
        window.set_window_title(&title);
    }

    fn pick_and_load_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_file_dialog_pending {
            return;
        }

        self.open_file_dialog_pending = true;
        cx.notify();

        cx.spawn_in(
            window,
            |this: WeakEntity<Self>, cx: &mut AsyncWindowContext| {
                let mut cx = cx.clone();

                async move {
                    let file = AsyncFileDialog::new()
                        .add_filter("M4A Audio", &["m4a"])
                        .pick_file()
                        .await;

                    let Some(this) = this.upgrade() else {
                        return;
                    };

                    let _ = cx.update_window_entity(&this, move |this, window, cx| {
                        this.open_file_dialog_pending = false;

                        if let Some(file) = file {
                            this.load_track(file.path().to_path_buf(), window, cx);
                        } else {
                            cx.notify();
                        }
                    });
                }
            },
        )
        .detach();
    }

    fn load_track(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !is_supported_audio_file(&path) {
            self.status_text = "Only .m4a files are supported".to_string();
            cx.notify();
            return;
        }

        let Some(audio) = self.audio.as_mut() else {
            self.status_text = "Audio engine is not available".to_string();
            cx.notify();
            return;
        };

        match audio.load(&path) {
            Ok(track) => {
                self.ui.track = Some(track);
                self.ui.position = Duration::ZERO;
                self.ui.status = PlaybackStatus::Playing;
                self.seek_drag_active = false;
                self.seek_started_from_end = false;
                self.pending_seek_target = None;
                self.retime_locked_index = None;
                self.retime_lock_until = None;
                self.restart_playback_clock_from(Duration::ZERO);
                self.status_text.clear();

                self.load_lyrics_for_path(&path);
                self.sync_current_lyric();
                self.sync_window_title(window);
                self.update_slider_from_position(window, cx);
                self.update_retime_slider_from_current_line(window, cx);
                cx.notify();
            }
            Err(err) => {
                self.ui = UiState::default();
                self.loaded_lrc_path = None;
                self.current_lyric_index = None;
                self.seek_drag_active = false;
                self.seek_started_from_end = false;
                self.pending_seek_target = None;
                self.retime_locked_index = None;
                self.retime_lock_until = None;
                self.playback_anchor_position = Duration::ZERO;
                self.playback_started_at = None;
                self.status_text = format!("Audio load failed: {err}");
                self.sync_window_title(window);
                self.update_slider_from_position(window, cx);
                self.update_retime_slider_from_current_line(window, cx);
                cx.notify();
            }
        }
    }

    fn load_lyrics_for_path(&mut self, audio_path: &Path) {
        let lrc_path = matching_lrc_path(audio_path);

        if !lrc_path.exists() {
            self.ui.lyrics.clear();
            self.loaded_lrc_path = None;
            self.current_lyric_index = None;
            self.retime_locked_index = None;
            self.retime_lock_until = None;
            self.ui.current_lyric = MISSING_LRC_TEXT.to_string();
            return;
        }

        match load_lrc_file(&lrc_path) {
            Ok(cues) => {
                self.ui.lyrics = cues;
                self.loaded_lrc_path = Some(lrc_path);
                self.current_lyric_index = None;
                self.retime_locked_index = None;
                self.retime_lock_until = None;
                self.ui.current_lyric = String::new();
            }
            Err(err) => {
                self.ui.lyrics.clear();
                self.loaded_lrc_path = None;
                self.current_lyric_index = None;
                self.retime_locked_index = None;
                self.retime_lock_until = None;
                self.ui.current_lyric.clear();
                self.status_text = format!("LRC parse failed: {err}");
            }
        }
    }

    fn reload_capture_processes(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let processes = list_capturable_processes()?;
        self.capture_processes = processes;
        let still_selected = self
            .selected_capture_pid
            .and_then(|pid| {
                self.capture_processes
                    .iter()
                    .find(|process| process.pid == pid)
            })
            .map(|process| process.pid);
        self.selected_capture_pid =
            still_selected.or_else(|| self.capture_processes.first().map(|process| process.pid));
        self.capture_status_text.clear();
        self.sync_capture_table(cx);
        Ok(())
    }

    fn current_capture_filter_query(&self, cx: &App) -> String {
        self.capture_filter_input.read(cx).value().to_string()
    }

    fn sync_capture_table(&mut self, cx: &mut Context<Self>) {
        let processes = self.capture_processes.clone();
        let filter_query = self.current_capture_filter_query(cx);
        let selected_pid = self.selected_capture_pid;
        let selected_pid = self.capture_table.update(cx, |table, cx| {
            table.delegate_mut().set_processes(processes);
            table.delegate_mut().set_filter_query(filter_query);
            table.refresh(cx);

            let selected_pid = selected_pid
                .and_then(|pid| table.delegate().row_index_for_pid(pid).map(|_| pid))
                .or_else(|| {
                    table
                        .delegate()
                        .process_at_row(0)
                        .map(|process| process.pid)
                });

            if let Some(selected_pid) = selected_pid {
                if let Some(row_ix) = table.delegate().row_index_for_pid(selected_pid) {
                    table.set_selected_row(row_ix, cx);
                } else {
                    table.clear_selection(cx);
                }
            } else {
                table.clear_selection(cx);
            }

            selected_pid
        });
        self.selected_capture_pid = selected_pid;
    }

    fn refresh_capture_processes(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.reload_capture_processes(cx) {
            self.capture_processes.clear();
            self.selected_capture_pid = None;
            self.capture_status_text = format!("Capture process list failed: {err}");
            self.sync_capture_table(cx);
        }

        cx.notify();
    }

    fn select_capture_process(&mut self, pid: i32, cx: &mut Context<Self>) {
        self.selected_capture_pid = Some(pid);
        self.capture_status_text.clear();
        cx.notify();
    }

    fn apply_capture_filter(&mut self, _: String, cx: &mut Context<Self>) {
        self.sync_capture_table(cx);
        self.capture_status_text.clear();
        cx.notify();
    }

    fn select_capture_process_at_row(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let selected_pid = {
            let table = self.capture_table.read(cx);
            table
                .delegate()
                .process_at_row(row_ix)
                .map(|process| process.pid)
        };

        if let Some(selected_pid) = selected_pid {
            self.select_capture_process(selected_pid, cx);
        }
    }

    fn selected_capture_process(&self) -> Option<&CapturableProcess> {
        let selected_pid = self.selected_capture_pid?;
        self.capture_processes
            .iter()
            .find(|process| process.pid == selected_pid)
    }

    fn sync_capture_selection_from_table(&mut self, cx: &mut Context<Self>) {
        let selected_pid = {
            let table = self.capture_table.read(cx);
            table
                .selected_row()
                .and_then(|row_ix| table.delegate().process_at_row(row_ix))
                .map(|process| process.pid)
        };

        self.selected_capture_pid = selected_pid;
    }

    fn toggle_capture_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.capture_session.is_some() {
            self.stop_capture_recording(cx);
        } else {
            self.start_capture_recording(window, cx);
        }
    }

    fn start_capture_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.capture_path_dialog_pending {
            return;
        }

        let Some(selected_pid) = self.selected_capture_pid else {
            self.capture_status_text = "Select a running app first".to_string();
            cx.notify();
            return;
        };

        if let Err(err) = self.reload_capture_processes(cx) {
            self.capture_processes.clear();
            self.selected_capture_pid = None;
            self.capture_status_text = format!("Capture process list failed: {err}");
            self.sync_capture_table(cx);
            cx.notify();
            return;
        }

        let Some(process) = self
            .capture_processes
            .iter()
            .find(|process| process.pid == selected_pid)
            .cloned()
        else {
            self.capture_status_text = "Selected app is no longer running".to_string();
            cx.notify();
            return;
        };

        if !process.is_capturable() {
            self.capture_status_text = format!(
                "{} is running but not currently producing audio. Start playback and try again.",
                process.name
            );
            cx.notify();
            return;
        }

        let suggested_name = default_output_filename(&process);
        self.capture_path_dialog_pending = true;
        cx.notify();

        cx.spawn_in(
            window,
            move |this: WeakEntity<Self>, cx: &mut AsyncWindowContext| {
                let mut cx = cx.clone();

                async move {
                    let output_path = AsyncFileDialog::new()
                        .add_filter("WAV Audio", &["wav"])
                        .set_file_name(&suggested_name)
                        .save_file()
                        .await;

                    let Some(this) = this.upgrade() else {
                        return;
                    };

                    let _ = cx.update_window_entity(&this, move |this, _window, cx| {
                        this.capture_path_dialog_pending = false;

                        if let Some(output_path) = output_path {
                            this.finish_start_capture_recording(
                                process,
                                output_path.path().to_path_buf(),
                                cx,
                            );
                        } else {
                            cx.notify();
                        }
                    });
                }
            },
        )
        .detach();
    }

    fn finish_start_capture_recording(
        &mut self,
        process: CapturableProcess,
        output_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        match CaptureSession::start(&process, output_path.clone()) {
            Ok(session) => {
                self.capture_session = Some(session);
                self.capture_status_text =
                    format!("Recording {} to {}", process.name, output_path.display());
            }
            Err(err) => {
                self.capture_status_text = format!("Capture start failed: {err}");
            }
        }

        cx.notify();
    }

    fn stop_capture_recording(&mut self, cx: &mut Context<Self>) {
        let Some(mut session) = self.capture_session.take() else {
            return;
        };

        let output_path = session.output_path().to_path_buf();
        match session.stop() {
            Ok(()) => {
                self.capture_status_text = format!("Saved recording to {}", output_path.display());
            }
            Err(err) => {
                self.capture_status_text = format!(
                    "Capture finalization failed for {}: {err}",
                    output_path.display()
                );
            }
        }

        cx.notify();
    }

    fn on_slider_event(
        &mut self,
        event: &SliderEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ignore_slider_events {
            return;
        }
        let SliderEvent::Change(value) = event;
        let fraction = value.end().clamp(0.0, 1.0) as f64;
        self.preview_seek_to_fraction(fraction, window, cx);
    }

    fn on_retime_slider_event(
        &mut self,
        event: &SliderEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ignore_retime_slider_events {
            return;
        }

        let SliderEvent::Change(value) = event;
        let fraction = value.end().clamp(0.0, 1.0) as f64;
        self.retime_current_lyric_to_fraction(fraction, window, cx);
    }

    fn on_volume_slider_event(&mut self, event: &SliderEvent, cx: &mut Context<Self>) {
        if self.ignore_volume_slider_events {
            return;
        }

        let SliderEvent::Change(value) = event;
        self.set_volume_level(value.end().clamp(MIN_LOG_VOLUME, MAX_VOLUME), cx);
    }

    fn preview_seek_to_fraction(
        &mut self,
        fraction: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(track_duration) = self.ui.track.as_ref().map(|track| track.duration) else {
            return;
        };

        if track_duration.is_zero() {
            return;
        }

        let target = track_duration.mul_f64(fraction.clamp(0.0, 1.0));
        if !self.seek_drag_active {
            self.seek_started_from_end = self.is_at_track_end(self.ui.position, track_duration);
        }
        self.seek_drag_active = true;
        self.pending_seek_target = Some(target);
        self.ui.position = self.clamp_to_track_duration(target);
        self.sync_current_lyric();
        self.update_retime_slider_from_current_line(window, cx);
        cx.notify();
    }

    fn on_mouse_up_anywhere(
        &mut self,
        _: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_pending_seek(window, cx);
    }

    fn commit_pending_seek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.seek_drag_active {
            return;
        }

        self.seek_drag_active = false;
        let seek_started_from_end = std::mem::take(&mut self.seek_started_from_end);
        let Some(target) = self.pending_seek_target.take() else {
            return;
        };

        let should_be_playing = matches!(self.ui.status, PlaybackStatus::Playing);

        self.ui.seek_in_progress = true;
        let seek_result = if seek_started_from_end {
            self.reload_source_and_seek(target, should_be_playing)
        } else {
            self.seek_existing_source(target)
        };

        match seek_result {
            Ok(()) => {
                self.ui.position = self.clamp_to_track_duration(target);
                if should_be_playing {
                    self.restart_playback_clock_from(self.ui.position);
                } else {
                    self.stop_playback_clock_at(self.ui.position);
                }
                self.status_text.clear();
                self.sync_current_lyric();
            }
            Err(err) => {
                self.status_text = format!("Seek failed: {err}");
            }
        }
        self.ui.seek_in_progress = false;

        self.update_slider_from_position(window, cx);
        self.update_retime_slider_from_current_line(window, cx);
        cx.notify();
    }

    fn seek_existing_source(&mut self, target: Duration) -> Result<(), String> {
        let Some(audio) = self.audio.as_mut() else {
            return Err("Audio engine is not available".to_string());
        };

        audio
            .seek(target)
            .map_err(|err| format!("Seek failed: {err}"))
    }

    fn reload_source_and_seek(
        &mut self,
        target: Duration,
        resume_playing: bool,
    ) -> Result<(), String> {
        let Some(path) = self.ui.track.as_ref().map(|track| track.path.clone()) else {
            return Err("No track loaded".to_string());
        };
        let Some(audio) = self.audio.as_mut() else {
            return Err("Audio engine is not available".to_string());
        };

        let track = audio
            .load(&path)
            .map_err(|err| format!("Audio reload failed: {err}"))?;
        self.ui.track = Some(track);

        audio
            .seek(target)
            .map_err(|err| format!("Seek failed: {err}"))?;
        if !resume_playing {
            audio
                .pause()
                .map_err(|err| format!("Playback error: {err}"))?;
        }

        Ok(())
    }

    fn retime_current_lyric_to_fraction(
        &mut self,
        fraction: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(track_duration) = self.ui.track.as_ref().map(|track| track.duration) else {
            return;
        };
        if track_duration.is_zero() {
            return;
        }

        let Some(current_index) = self.effective_retime_index() else {
            return;
        };
        if current_index >= self.ui.lyrics.len() {
            return;
        }

        let Some(lrc_path) = self.loaded_lrc_path.clone() else {
            self.status_text = "No writable .lrc file is loaded".to_string();
            cx.notify();
            return;
        };

        let mut updated_cues = self.ui.lyrics.clone();
        let target = track_duration.mul_f64(fraction.clamp(0.0, 1.0));
        let edited_text = updated_cues[current_index].text.clone();
        updated_cues[current_index].ts = target;
        updated_cues.sort_by_key(|cue| cue.ts);
        let edited_new_index = updated_cues
            .iter()
            .position(|cue| cue.ts == target && cue.text == edited_text)
            .or_else(|| current_lyric_index(&updated_cues, self.ui.position));

        match write_lrc_file(&lrc_path, &updated_cues) {
            Ok(()) => {
                self.ui.lyrics = updated_cues;
                self.retime_locked_index = edited_new_index;
                self.retime_lock_until = Some(Instant::now() + RETIME_LOCK_DURATION);
                self.status_text.clear();
                self.sync_current_lyric();
                self.update_retime_slider_from_current_line(window, cx);
            }
            Err(err) => {
                self.status_text = format!("LRC write failed: {err}");
            }
        }

        cx.notify();
    }

    fn toggle_playback(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.ui.track.is_none() {
            return;
        }

        let Some(audio) = self.audio.as_mut() else {
            self.status_text = "Audio engine is not available".to_string();
            cx.notify();
            return;
        };

        let result = if matches!(self.ui.status, PlaybackStatus::Playing) {
            audio.pause()
        } else {
            audio.play()
        };

        match result {
            Ok(()) => {
                if matches!(self.ui.status, PlaybackStatus::Playing) {
                    let paused_at = self.current_clock_position();
                    self.ui.status = PlaybackStatus::Paused;
                    self.stop_playback_clock_at(paused_at);
                    self.ui.position = paused_at;
                } else {
                    self.ui.status = PlaybackStatus::Playing;
                    self.restart_playback_clock_from(self.ui.position);
                }
            }
            Err(err) => {
                self.status_text = format!("Playback error: {err}");
            }
        }

        cx.notify();
    }

    fn set_volume_level(&mut self, level: f32, cx: &mut Context<Self>) {
        self.volume = level.clamp(MIN_LOG_VOLUME, MAX_VOLUME);
        // Treat only the minimum quantized bucket as mute so the far-left thumb
        // position is silent without collapsing a larger portion of the slider.
        let applied_volume = if self.volume <= MIN_LOG_VOLUME + (VOLUME_STEP / 2.0) {
            0.0
        } else {
            self.volume
        };

        if let Some(audio) = self.audio.as_mut() {
            if let Err(err) = audio.set_volume(applied_volume) {
                self.status_text = format!("Volume error: {err}");
            }
        }

        cx.notify();
    }

    fn sync_current_lyric(&mut self) {
        if self.ui.lyrics.is_empty() {
            self.current_lyric_index = None;
            self.retime_locked_index = None;
            self.retime_lock_until = None;
            if self.ui.current_lyric != MISSING_LRC_TEXT {
                self.ui.current_lyric.clear();
            }
            return;
        }

        self.current_lyric_index = current_lyric_index(&self.ui.lyrics, self.ui.position);
        self.ui.current_lyric = current_lyric_line(&self.ui.lyrics, self.ui.position)
            .unwrap_or("")
            .to_string();
    }

    fn update_slider_from_position(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fraction = self.progress_fraction() as f32;
        if (fraction - self.last_slider_fraction).abs() < f32::EPSILON {
            return;
        }

        self.last_slider_fraction = fraction;
        self.ignore_slider_events = true;
        self.progress_slider
            .update(cx, |slider, cx| slider.set_value(fraction, window, cx));
        self.ignore_slider_events = false;
    }

    fn update_retime_slider_from_current_line(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fraction = self.retime_fraction() as f32;
        if (fraction - self.last_retime_fraction).abs() < f32::EPSILON {
            return;
        }

        self.last_retime_fraction = fraction;
        self.ignore_retime_slider_events = true;
        self.retime_slider
            .update(cx, |slider, cx| slider.set_value(fraction, window, cx));
        self.ignore_retime_slider_events = false;
    }

    fn update_volume_slider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let level = self.volume.clamp(MIN_LOG_VOLUME, MAX_VOLUME);
        if (level - self.last_volume_fraction).abs() < f32::EPSILON {
            return;
        }

        self.last_volume_fraction = level;
        self.ignore_volume_slider_events = true;
        self.volume_slider
            .update(cx, |slider, cx| slider.set_value(level, window, cx));
        self.ignore_volume_slider_events = false;
    }

    fn progress_fraction(&self) -> f64 {
        let Some(track) = self.ui.track.as_ref() else {
            return 0.0;
        };

        if track.duration.is_zero() {
            0.0
        } else {
            (self.ui.position.as_secs_f64() / track.duration.as_secs_f64()).clamp(0.0, 1.0)
        }
    }

    fn retime_fraction(&self) -> f64 {
        let Some(track) = self.ui.track.as_ref() else {
            return 0.0;
        };

        if track.duration.is_zero() {
            return 0.0;
        }

        let cue_ts = self.current_lyric_timestamp();
        (cue_ts.as_secs_f64() / track.duration.as_secs_f64()).clamp(0.0, 1.0)
    }

    fn current_lyric_timestamp(&self) -> Duration {
        self.effective_retime_index()
            .and_then(|idx| self.ui.lyrics.get(idx))
            .map(|cue| cue.ts)
            .unwrap_or_default()
    }

    fn can_edit_current_lyric_ts(&self) -> bool {
        let has_known_duration = self
            .ui
            .track
            .as_ref()
            .map(|track| !track.duration.is_zero())
            .unwrap_or(false);

        has_known_duration
            && self.loaded_lrc_path.is_some()
            && self.effective_retime_index().is_some()
            && !self.ui.lyrics.is_empty()
    }

    fn next_lyric_index(&self) -> Option<usize> {
        if self.ui.lyrics.is_empty() {
            return None;
        }

        match self.current_lyric_index {
            Some(idx) => (idx + 1 < self.ui.lyrics.len()).then_some(idx + 1),
            None => Some(0),
        }
    }

    fn next_lyric_text(&self) -> String {
        self.next_lyric_index()
            .and_then(|idx| self.ui.lyrics.get(idx))
            .map(|cue| cue.text.clone())
            .unwrap_or_else(|| " ".to_string())
    }

    fn lyric_transition_progress_fraction(&self) -> f32 {
        let cues = &self.ui.lyrics;
        if cues.is_empty() {
            return 0.0;
        }

        let position = self.ui.position;
        match (self.current_lyric_index, self.next_lyric_index()) {
            (Some(current_idx), Some(next_idx)) => {
                let start = cues[current_idx].ts;
                let end = cues[next_idx].ts;
                progress_between_timestamps(position, start, end)
            }
            (None, Some(next_idx)) => {
                let end = cues[next_idx].ts;
                progress_between_timestamps(position, Duration::ZERO, end)
            }
            (Some(_), None) => 1.0,
            (None, None) => 0.0,
        }
    }

    fn effective_retime_index(&self) -> Option<usize> {
        let idx = if self.is_retime_lock_active() {
            self.retime_locked_index.or(self.current_lyric_index)
        } else {
            self.current_lyric_index
        }?;

        (idx < self.ui.lyrics.len()).then_some(idx)
    }

    fn is_retime_lock_active(&self) -> bool {
        self.retime_lock_until
            .is_some_and(|until| Instant::now() <= until)
    }

    fn refresh_retime_lock(&mut self) {
        if !self.is_retime_lock_active() {
            self.retime_locked_index = None;
            self.retime_lock_until = None;
        }
    }

    fn is_at_track_end(&self, position: Duration, duration: Duration) -> bool {
        !duration.is_zero() && duration.saturating_sub(position) <= END_SNAP_EPSILON
    }

    fn clamp_to_track_duration(&self, position: Duration) -> Duration {
        let Some(track) = self.ui.track.as_ref() else {
            return Duration::ZERO;
        };

        if track.duration.is_zero() {
            position
        } else {
            std::cmp::min(position, track.duration)
        }
    }
}

impl Render for PlayerApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_playback_from_clock(window, cx);
        self.sync_capture_selection_from_table(cx);

        let has_track = self.ui.track.is_some();
        let file_name = self
            .ui
            .track
            .as_ref()
            .map(|track| track.display_name.clone())
            .unwrap_or_else(|| "No file loaded".to_string());

        let total_duration = self
            .ui
            .track
            .as_ref()
            .map(|track| track.duration)
            .unwrap_or_default();
        let can_adjust_volume = self.audio.is_some();
        let retime_position = self.current_lyric_timestamp();
        let can_retime = self.can_edit_current_lyric_ts();
        let next_lyric_line = self.next_lyric_text();
        let lyric_transition_progress = self.lyric_transition_progress_fraction().clamp(0.0, 1.0);
        let volume_icon_color = if self.volume <= MIN_LOG_VOLUME {
            cx.theme().muted_foreground
        } else {
            cx.theme().foreground
        };
        let selected_capture_process = self.selected_capture_process().cloned();
        let is_capture_recording = self.capture_session.is_some();
        let is_capture_dialog_pending = self.capture_path_dialog_pending;
        let capture_button_label = if is_capture_recording {
            "Stop Recording"
        } else if is_capture_dialog_pending {
            "Choose Output..."
        } else {
            "Record App to WAV"
        };
        let open_button_label = if self.open_file_dialog_pending {
            "Opening..."
        } else {
            "Open"
        };
        let capture_summary = selected_capture_process
            .as_ref()
            .map(|process| format!("{} [{}]", process.display_label(), process.status_label()))
            .unwrap_or_else(|| "No app selected".to_string());

        let play_pause_label = if matches!(self.ui.status, PlaybackStatus::Playing) {
            "Pause"
        } else {
            "Play"
        };

        let lyric_line = if self.ui.current_lyric.is_empty() {
            " ".to_string()
        } else {
            self.ui.current_lyric.clone()
        };
        // The default ghost hover is too close to the secondary panel surface in dark mode.
        let capture_action_button_style = ButtonCustomVariant::new(cx)
            .color(cx.theme().transparent)
            .foreground(cx.theme().secondary_foreground)
            .border(cx.theme().transparent)
            .shadow(false)
            .hover(if cx.theme().mode.is_dark() {
                cx.theme().secondary.lighten(0.3).opacity(0.95)
            } else {
                cx.theme().secondary.darken(0.1).opacity(0.8)
            })
            .active(if cx.theme().mode.is_dark() {
                cx.theme().secondary.lighten(0.45).opacity(0.95)
            } else {
                cx.theme().secondary.darken(0.2).opacity(0.8)
            });

        v_flex()
            .size_full()
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up_anywhere))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up_anywhere))
            .bg(cx.theme().background)
            .child(
                TitleBar::new().child(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_sm()
                                .font_semibold()
                                .child("lyrsync"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(file_name),
                        )
                        .child(
                            Button::new("open-file-titlebar")
                                .ghost()
                                .compact()
                                .label(open_button_label)
                                .disabled(self.open_file_dialog_pending)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_and_load_file(window, cx)
                                })),
                        ),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px_6()
                    .pt_4()
                    .pb_6()
                    .gap_4()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_center()
                            .child(
                                Slider::new(&self.progress_slider)
                                    .disabled(!has_track)
                                    .w_full(),
                            )
                            .child(
                                div()
                                    .w(px(132.0))
                                    .text_right()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(format!(
                                        "{} / {}",
                                        format_duration_with_millis(self.ui.position),
                                        format_duration(total_duration)
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_center()
                            .child(
                                Button::new("play-pause")
                                    .label(play_pause_label)
                                    .disabled(!has_track)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_playback(window, cx)
                                    })),
                            )
                            .child(div().flex_1())
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div().flex_shrink_0().child(
                                            Icon::new(AppIconName::Volume2)
                                                .size_4()
                                                .text_color(volume_icon_color),
                                        ),
                                    )
                                    .child(
                                        Slider::new(&self.volume_slider)
                                            .disabled(!can_adjust_volume)
                                            .w(px(120.0)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .p_4()
                            .rounded_lg()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().secondary)
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_3()
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_sm()
                                                    .font_semibold()
                                                    .child("App Audio Capture"),
                                            )
                                            .child(
                                                Button::new("refresh-capture-apps")
                                                    .custom(capture_action_button_style)
                                                    .small()
                                                    .label("Refresh")
                                                    .disabled(
                                                        is_capture_recording
                                                            || is_capture_dialog_pending,
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.refresh_capture_processes(cx)
                                                    })),
                                            )
                                            .child(
                                                Button::new("toggle-capture-recording")
                                                    .custom(capture_action_button_style)
                                                    .small()
                                                    .label(capture_button_label)
                                                    .disabled(
                                                        is_capture_dialog_pending
                                                            || (!is_capture_recording
                                                                && selected_capture_process
                                                                    .is_none()),
                                                    )
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.toggle_capture_recording(
                                                                window, cx,
                                                            )
                                                        },
                                                    )),
                                            ),
                                    )
                                    .child(
                                        Input::new(&self.capture_filter_input)
                                            .small()
                                            .prefix(IconName::Search),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .text_sm()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(capture_summary),
                                    )
                                    .child(
                                        div().w_full().h(px(180.0)).child(
                                            Table::new(&self.capture_table)
                                                .small()
                                                .stripe(true)
                                                .scrollbar_visible(true, true),
                                        ),
                                    )
                                    .when(!self.capture_status_text.is_empty(), |this| {
                                        this.child(
                                            div()
                                                .w_full()
                                                .text_sm()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(self.capture_status_text.clone()),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .p_6()
                            .flex()
                            .overflow_hidden()
                            .items_center()
                            .justify_center()
                            .text_center()
                            .text_xl()
                            .font_semibold()
                            .rounded_lg()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().secondary)
                            .child(
                                v_flex()
                                    .w_full()
                                    .h_full()
                                    .min_h_0()
                                    .items_center()
                                    .justify_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .w_full()
                                            .text_center()
                                            .text_xl()
                                            .font_semibold()
                                            .child(lyric_line),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .text_center()
                                            .text_sm()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(next_lyric_line),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(cx.theme().border.opacity(0.35))
                                            .child(
                                                div()
                                                    .h_full()
                                                    .w(relative(lyric_transition_progress))
                                                    .rounded_full()
                                                    .bg(cx.theme().foreground.opacity(0.5)),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_center()
                            .child(
                                Slider::new(&self.retime_slider)
                                    .disabled(!can_retime)
                                    .w_full(),
                            )
                            .child(
                                div()
                                    .w(px(132.0))
                                    .text_right()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(format!(
                                        "{} / {}",
                                        format_duration_with_millis(retime_position),
                                        format_duration(total_duration)
                                    )),
                            ),
                    )
                    .when(!self.status_text.is_empty(), |this: gpui::Div| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(self.status_text.clone()),
                        )
                    }),
            )
    }
}

fn is_supported_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("m4a"))
        .unwrap_or(false)
}

fn format_duration(duration: Duration) -> String {
    let total_secs = duration.as_secs();
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;

    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

fn format_duration_with_millis(duration: Duration) -> String {
    let total_secs = duration.as_secs();
    let millis = duration.subsec_millis();
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;

    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
    } else {
        format!("{minutes:02}:{seconds:02}.{millis:03}")
    }
}

fn progress_between_timestamps(position: Duration, start: Duration, end: Duration) -> f32 {
    if end <= start {
        return 1.0;
    }

    let pos_ms = position.as_secs_f64();
    let start_ms = start.as_secs_f64();
    let end_ms = end.as_secs_f64();
    let span = end_ms - start_ms;
    if span <= f64::EPSILON {
        return 1.0;
    }

    ((pos_ms - start_ms) / span).clamp(0.0, 1.0) as f32
}
