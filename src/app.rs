//! The application: state, worker plumbing and the whole drawn interface.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Key, Pos2, Rect,
    Response, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, Vec2,
    ViewportCommand,
};

use crate::a11y::{self, ButtonSemantic};
use crate::estimate::{EstimateRequest, EstimateWindow, SampleEstimator};
use crate::ffmpeg::FfmpegSource;
use crate::hdr2sdr::HdrSource;
use crate::i18n::{tf, tr, Lang};
use crate::formats::{
    backend_by_key, backends_for, build_video_args_for, default_template, first_backend_for, knob_summary_for, scale_filter,
    staged_common_args, Backend, FileNameMode, OutputTemplate, ProResProfile, Quality, Resolution, VideoCodec,
    ALL_BACKENDS, OUTPUT_TEMPLATES,
};
use crate::theme::{self, Palette, ThemeKind, UiScale};
use crate::update::{self, ReleaseManifest, UpdateReport, UpdateStage, UpdaterEvent};
use crate::p0::{self, AudioFormat, OutputContent, TaskExtras};
use crate::preview::PreviewEngine;
use crate::subtitles::{self, EmbeddedSubtitle};
use crate::subtitle_style::SubtitleStyle;
use crate::task_exec::prepare_batch;
use crate::task_model::{
    classify_worker_failure, FailureReason, FailureReport, Lifecycle, Task, TaskInput, TaskKind,
    TaskParams, TaskQueue, TaskState,
};
use crate::worker::{BatchControl, BatchJob, FailKind, FileOutcome, WorkerEvent};
use crate::target_size::{self, TargetSizeInputError};
use crate::{explorer, ffmpeg, icons, naming, notifications, platform, progress, settings, shell_integration, worker};

const HEADER_H: f32 = 62.0;
/// Footer: 84 px transport/readout row + 28 px lifecycle status strip.
const FOOTER_H: f32 = 112.0;
const STATUS_BAR_H: f32 = 28.0;
const SIDEBAR_W: f32 = 344.0;
const PAD_X: f32 = 24.0;
/// Compact row height shared by both lists, so two stacked troughs still show
/// a dozen tasks in the default window.
const ROW_H: f32 = 42.0;

/// Logical egui-point inner size for a magnified window. Enlarging the preset
/// magnifies every point, so keeping the same physical window would silently
/// shrink the workspace. Instead ask for a window `new_factor / old_factor`
/// wider and taller, capped to the usable monitor area. Returns the target in
/// the *new* zoom's egui points, or None when already maximized/fullscreen or
/// when there is no room to grow.
/// `usable_native` is the monitor work area (taskbar excluded) in native
/// zoom-independent logical points.
fn magnified_window_target(
    current_logical: [f32; 2],
    usable_native: Option<[f32; 2]>,
    old_factor: f32,
    new_factor: f32,
) -> Option<[f32; 2]> {
    let valid = current_logical.iter().all(|v| v.is_finite() && *v > 0.0)
        && old_factor.is_finite()
        && new_factor.is_finite()
        && old_factor > 0.0
        && new_factor > old_factor;
    if !valid {
        return None;
    }
    let usable_native = usable_native?;
    if !usable_native.iter().all(|v| v.is_finite() && *v > 0.0) {
        return None;
    }
    let current_native = [current_logical[0] * old_factor, current_logical[1] * old_factor];
    let desired_native = [current_logical[0] * new_factor, current_logical[1] * new_factor];
    let mut target_native = [0.0f32; 2];
    let mut grows = false;
    for axis in 0..2 {
        let usable = (usable_native[axis] - settings::WINDOW_GROWTH_SAFE_MARGINS[axis]).max(current_native[axis]);
        let asked = desired_native[axis].min(usable);
        target_native[axis] = asked;
        if asked > current_native[axis] + 0.5 {
            grows = true;
        }
    }
    grows.then(|| [target_native[0] / new_factor, target_native[1] / new_factor])
}

/// A native window-size request issued once egui has committed a new zoom
/// factor. Viewport commands are converted to physical pixels with the zoom
/// active at the end of that pass, so the request has to wait for the pass
/// after `set_zoom_factor` rather than using the outgoing zoom's units.
#[derive(Clone, Copy, Debug)]
struct PendingScaleResize {
    /// Inner size in the new zoom's egui points. None for a zoom-out, a
    /// maximized window, or a window already filling the usable monitor.
    target: Option<[f32; 2]>,
    sent_at: Option<Instant>,
}

/// Top-left outer position that centers a decorated window on a primary
/// monitor whose logical origin is (0, 0). eframe's own `centered` option
/// places the *inner* size at a position halfway across the monitor, which
/// leaves the title bar and frame visibly below/right of true center. This
/// uses the real outer rect reported by the windowing backend, including
/// decorations, and never remembers or restores any previous x/y.
fn centered_outer_position(monitor_size: Vec2, outer_size: Vec2) -> Option<Pos2> {
    centered_outer_position_in(pos2(0.0, 0.0), monitor_size, outer_size)
}

/// Center a decorated outer frame inside an arbitrary usable area (egui
/// points), never pushing its top-left above the area origin when the frame
/// is larger than the area.
fn centered_outer_position_in(area_min: Pos2, area_size: Vec2, outer_size: Vec2) -> Option<Pos2> {
    let finite = area_min.x.is_finite()
        && area_min.y.is_finite()
        && area_size.x.is_finite()
        && area_size.y.is_finite()
        && outer_size.x.is_finite()
        && outer_size.y.is_finite();
    if !finite || area_size.x <= 0.0 || area_size.y <= 0.0 || outer_size.x <= 0.0 || outer_size.y <= 0.0 {
        return None;
    }
    let offset = ((area_size - outer_size).max(Vec2::ZERO)) * 0.5;
    Some(pos2((area_min.x + offset.x).floor(), (area_min.y + offset.y).floor()))
}

/// Center an outer window frame in the native work area at a given interface
/// zoom. Egui's screen/outer coordinates are effective points, so the native
/// work area is divided by the zoom before centering.
fn centered_in_work_area(work_area_native: [f32; 4], zoom: f32, outer_size: Vec2) -> Option<Pos2> {
    if !zoom.is_finite() || zoom <= 0.0 || !work_area_native.iter().all(|v| v.is_finite()) {
        return None;
    }
    centered_outer_position_in(
        pos2(work_area_native[0] / zoom, work_area_native[1] / zoom),
        vec2(work_area_native[2] / zoom, work_area_native[3] / zoom),
        outer_size,
    )
}

// ------------------------------------------------------------------ state types

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeState {
    Pending,
    Available,
    Unavailable,
}

/// Stable identity of a task row. A worker event names its slot in the batch
/// (`idx`); the slot maps to this id, so rows may leave the pending queue for
/// the completed list mid-batch without ever shifting another file's events.
type ItemId = u64;

#[derive(Clone, Debug)]
enum RowStatus {
    /// In the pending queue; conversion has not started for this file yet.
    Pending,
    /// Claimed by a worker in the running batch. `finalizing` means encoding
    /// reached the end and FFmpeg is assembling/publishing the final MP4; it is
    /// still live work, never green until published. While the batch is paused
    /// these rows are drawn neutral and frozen, but keep their live fields so
    /// resuming needs no synthetic state transition.
    Running { pct: Option<f64>, eta: Option<f64>, finalizing: bool },
    /// Finished successfully and kept in the completed list.
    Done { final_path: String },
    /// Finished unsuccessfully and kept in the completed list. `reason` is the
    /// friendly classification; `detail` stays the raw engine text so it can be
    /// searched or copied verbatim.
    Failed { detail: String, reason: Option<FailureReason> },
}

#[derive(Clone, Debug)]
struct FileItem {
    id: ItemId,
    path: String,
    name: String,
    folder: String,
    ext: String,
    size: Option<u64>,
    /// The output path planned for this item in the pending queue. Latched
    /// onto the item when a batch starts, so history can show the planned
    /// destination of a failed attempt and moving other rows never
    /// desynchronises names.
    planned: Option<String>,
    status: RowStatus,
    expanded: bool,
    /// Runtime-only feedback: the worker detected this HDR source and is
    /// automatically adapting its colours to SDR. Cleared when a fresh run
    /// claims the item; never a user setting.
    auto_color: Option<HdrSource>,
}

impl FileItem {
    fn from_path(id: ItemId, path: String) -> Self {
        let p = Path::new(&path);
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
        let folder = p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_uppercase())
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| "FILE".to_string());
        let size = std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len());
        FileItem { id, path, name, folder, ext, size, planned: None, status: RowStatus::Pending, expanded: false, auto_color: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeKind {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
struct Notice {
    kind: NoticeKind,
    title: String,
    body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogTone {
    Normal,
    Dim,
    Good,
    Bad,
    Accent,
}

#[derive(Clone, Debug)]
struct LogLine {
    /// Local wall-clock time when the entry was written, `HH:MM:SS`.
    stamp: String,
    text: String,
    tone: LogTone,
}

impl LogLine {
    fn plain(&self) -> String {
        format!("[{}] {}", self.stamp, self.text)
    }
}

/// Native viewport id for the floating conversion log. It is a real top-level
/// OS window owned by the same event loop, not an egui panel in the main UI.
fn log_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("anque-video-converter.log-window")
}

const LOG_WINDOW_SIZE: [f32; 2] = [920.0, 560.0];
const LOG_WINDOW_MIN_SIZE: [f32; 2] = [560.0, 340.0];

fn clock_stamp(hour: u16, minute: u16, second: u16) -> String {
    format!("{hour:02}:{minute:02}:{second:02}")
}

#[cfg(windows)]
fn local_clock() -> String {
    #[repr(C)]
    struct WinSystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(time: *mut WinSystemTime);
    }
    let mut time = WinSystemTime { year: 0, month: 0, day_of_week: 0, day: 0, hour: 0, minute: 0, second: 0, milliseconds: 0 };
    unsafe { GetLocalTime(&mut time) };
    clock_stamp(time.hour, time.minute, time.second)
}

#[cfg(not(windows))]
fn local_clock() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        % 86_400;
    clock_stamp((seconds / 3_600) as u16, ((seconds % 3_600) / 60) as u16, (seconds % 60) as u16)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatchPhase {
    Running,
    Paused,
}

struct BatchRun {
    id: u64,
    /// The sealed task this batch belongs to.
    task_id: u64,
    control: Option<BatchControl>,
    /// Wall time accumulated only while the batch was actually running.
    active_elapsed: f64,
    active_since: Option<Instant>,
    phase: BatchPhase,
    backend_key: &'static str,
    /// Output template latched for the whole batch.
    template: &'static OutputTemplate,
    quality: Quality,
    /// Target-size cap latched for this batch. `Some` means the quality tier
    /// was replaced by two-pass/single-pass bitrate encoding.
    target_size_mib: Option<u64>,
    /// ProRes profile latched for this batch; only used with a ProRes template.
    prores_profile: ProResProfile,
    resolution: Resolution,
    /// Filename mode latched for this batch. Changing the sidebar setting
    /// while running or paused only affects the next batch.
    file_name_mode: FileNameMode,
    /// P0 batch settings latched for footer readouts and next-batch badges.
    output_content: OutputContent,
    audio_format: AudioFormat,
    remux_only: bool,
    /// Latched Separate fast-path choice, for truthful footer copy and
    /// next-batch badges while a running task keeps its own snapshot.
    copy_video_stream: bool,
    /// Task id for every worker slot, parallel to `fractions` / `displayed`.
    item_ids: Vec<ItemId>,
    total: usize,
    finished: usize,
    succeeded: usize,
    failed: usize,
    fractions: Vec<f64>,
    displayed: Vec<f64>,
    stopping: bool,
}

impl BatchRun {
    fn active_elapsed(&self) -> f64 {
        self.active_elapsed + self.active_since.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0)
    }

    fn pause_timer(&mut self) {
        if let Some(t) = self.active_since.take() {
            self.active_elapsed += t.elapsed().as_secs_f64();
        }
    }

    fn resume_timer(&mut self) {
        if self.active_since.is_none() {
            self.active_since = Some(Instant::now());
        }
    }
}

struct Completion {
    stopped: bool,
    done: usize,
    failed: usize,
    total: usize,
    elapsed: f64,
}

/// Everything the draft area owned before entering snapshot-edit mode, so the
/// user's unfinished draft is stashed in memory and restored untouched.
struct DraftStash {
    target_size_mb: Option<u32>,
    target_size_text: String,
    draft_merge: bool,
    copy_video_stream: bool,
    queue: Vec<FileItem>,
    extras: HashMap<ItemId, TaskExtras>,
    selected: HashSet<usize>,
    focus_idx: Option<usize>,
    anchor_idx: Option<usize>,
    template: &'static OutputTemplate,
    prores_profile: ProResProfile,
    quality: Quality,
    resolution: Resolution,
    file_name_mode: FileNameMode,
    custom_name: String,
    custom_name_dirty: bool,
    output_text: String,
    output_content: OutputContent,
    audio_format: AudioFormat,
    remux_only: bool,
    loudness: bool,
    selected_backend: Option<&'static str>,
    preview_dirty: bool,
}

struct EditSession {
    task_id: u64,
    original: Task,
    stash: DraftStash,
}

/// Per-group animation alpha (1 = enabled, ~0.38 = dimmed/disabled).
#[derive(Clone, Copy)]
struct ControlAnim {
    video_template: f32,
    video_encoder: f32,
    quality: f32,
    resolution: f32,
    audio_format: f32,
    loudness: f32,
    output_content: f32,
    remux_switch: f32,
    file_name_mode: f32,
}

impl ControlAnim {
    fn new(on: bool) -> Self {
        let v = if on { 1.0 } else { 0.38 };
        Self {
            video_template: v,
            video_encoder: v,
            quality: v,
            resolution: v,
            audio_format: v,
            loudness: v,
            output_content: v,
            remux_switch: v,
            file_name_mode: v,
        }
    }
    fn snap(&mut self, cs: &crate::task_model::ControlState) {
        let t = |on: bool| if on { 1.0 } else { 0.38 };
        self.video_template = t(cs.video_template);
        self.video_encoder = t(cs.video_encoder);
        self.quality = t(cs.quality);
        self.resolution = t(cs.resolution);
        self.audio_format = t(cs.audio_format);
        self.loudness = t(cs.loudness);
        self.output_content = t(cs.output_content);
        self.remux_switch = t(cs.remux_switch);
        self.file_name_mode = t(cs.file_name_mode);
    }
    fn approach(&mut self, cs: &crate::task_model::ControlState, dt: f32) {
        let k = 1.0 - (-dt * 15.0).exp();
        let step = |cur: &mut f32, on: bool| {
            let target = if on { 1.0 } else { 0.38 };
            *cur += (target - *cur) * k;
        };
        step(&mut self.video_template, cs.video_template);
        step(&mut self.video_encoder, cs.video_encoder);
        step(&mut self.quality, cs.quality);
        step(&mut self.resolution, cs.resolution);
        step(&mut self.audio_format, cs.audio_format);
        step(&mut self.loudness, cs.loudness);
        step(&mut self.output_content, cs.output_content);
        step(&mut self.remux_switch, cs.remux_switch);
        step(&mut self.file_name_mode, cs.file_name_mode);
    }
    fn settled(&self, cs: &crate::task_model::ControlState) -> bool {
        let t = |on: bool| if on { 1.0 } else { 0.38 };
        (self.video_template - t(cs.video_template)).abs() < 0.002
            && (self.video_encoder - t(cs.video_encoder)).abs() < 0.002
            && (self.quality - t(cs.quality)).abs() < 0.002
            && (self.resolution - t(cs.resolution)).abs() < 0.002
            && (self.audio_format - t(cs.audio_format)).abs() < 0.002
            && (self.loudness - t(cs.loudness)).abs() < 0.002
            && (self.output_content - t(cs.output_content)).abs() < 0.002
            && (self.remux_switch - t(cs.remux_switch)).abs() < 0.002
            && (self.file_name_mode - t(cs.file_name_mode)).abs() < 0.002
    }
}

/// A moving tonal thumb for segmented choices and the loudness switch.
/// Coordinates are relative to the control's outer track so scrolling the
/// sidebar can never pull an in-flight thumb away from its track.
#[derive(Clone, Copy, Debug, Default)]
struct SlideAnim {
    rect: [f32; 4],
    valid: bool,
    moving: bool,
}

impl SlideAnim {
    /// Exponentially approach the target rect; snap once within 0.04 px.
    /// Returns true when settled. The first observation snaps immediately so
    /// restored preferences never play a startup animation.
    fn approach(&mut self, target: [f32; 4], dt: f32) -> bool {
        if !self.valid {
            self.rect = target;
            self.valid = true;
            self.moving = false;
            return true;
        }
        let k = 1.0 - (-dt.clamp(0.0, 0.1) * 18.0).exp();
        let mut done = true;
        for (cur, want) in self.rect.iter_mut().zip(target) {
            let diff = want - *cur;
            *cur += diff * k;
            if diff.abs() > 0.04 {
                done = false;
            }
        }
        if done {
            self.rect = target;
        }
        self.moving = !done;
        done
    }

    fn rect_in(&self, track: Rect) -> Rect {
        Rect::from_min_size(pos2(track.left() + self.rect[0], track.top() + self.rect[1]), vec2(self.rect[2], self.rect[3]))
    }
}

/// Independent sliding thumbs for every segmented control in the app.
#[derive(Clone, Copy, Debug, Default)]
struct SegmentAnimations {
    output_content: SlideAnim,
    audio_format: SlideAnim,
    copy_video: SlideAnim,
    encoding: SlideAnim,
    quality: SlideAnim,
    prores: SlideAnim,
    resolution: SlideAnim,
    file_name: SlideAnim,
    language: SlideAnim,
    loudness: SlideAnim,
    notifications: SlideAnim,
    notification_volume: SlideAnim,
    ui_scale: SlideAnim,
    context_menu: SlideAnim,
    output_integrity: SlideAnim,
}

impl SegmentAnimations {
    /// A control can disappear mid-slide (e.g. switching to audio-only hides
    /// the video quality tier). Visibility is decided while drawing, so clear
    /// last frame's flags first; only controls actually drawn and still
    /// approaching their target keep requesting frames. Hidden thumbs resume
    /// from where they stopped when their control returns.
    fn begin_frame(&mut self) {
        for a in [
            &mut self.output_content,
            &mut self.audio_format,
            &mut self.copy_video,
            &mut self.encoding,
            &mut self.quality,
            &mut self.prores,
            &mut self.resolution,
            &mut self.file_name,
            &mut self.language,
            &mut self.loudness,
            &mut self.notifications,
            &mut self.notification_volume,
            &mut self.ui_scale,
            &mut self.context_menu,
            &mut self.output_integrity,
        ] {
            a.moving = false;
        }
    }

    fn any_moving(&self) -> bool {
        [
            self.output_content,
            self.audio_format,
            self.copy_video,
            self.encoding,
            self.quality,
            self.prores,
            self.resolution,
            self.file_name,
            self.language,
            self.loudness,
            self.notifications,
            self.notification_volume,
            self.ui_scale,
            self.context_menu,
            self.output_integrity,
        ]
        .iter()
        .any(|a| a.moving)
    }
}

/// One-shot horizontal shake for an error badge: three decaying cycles over
/// 0.42 s. Zero at both ends so it can never look like a looping attention
/// grab; the coral colour and warning words remain the persistent signal.
const ERROR_SHAKE_SECS: f32 = 0.42;
fn failure_shake_dx(age: f32) -> f32 {
    if !age.is_finite() || age <= 0.0 || age >= ERROR_SHAKE_SECS {
        return 0.0;
    }
    let t = age / ERROR_SHAKE_SECS;
    let decay = (1.0 - t) * (1.0 - t);
    3.0 * decay * (age * std::f32::consts::TAU * 7.0).sin()
}

/// Overall run accounting across sequentially dispatched tasks.
struct RunInfo {
    finished_tasks: usize,
    done_files: usize,
    failed_files: usize,
    elapsed: f64,
    active_since: Option<Instant>,
}

enum ProbeEvent {
    Version { generation: u64, version: String },
    Backend { generation: u64, key: &'static str, available: bool },
    /// One codec's backends finished their trial runs.
    Done { generation: u64, video: VideoCodec },
}

/// One real trial-run pass over a single codec's backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProbeJob {
    video: VideoCodec,
    /// Print FFmpeg's version banner before this job (the launch pass only).
    report_version: bool,
}

/// Work plan shared by the UI and its single background probe worker. One
/// worker keeps every real trial encode strictly sequential, so probing all
/// codecs at launch never initialises several hardware encoders at once.
#[derive(Default)]
struct ProbeSchedule {
    /// Bumped whenever cached verdicts are invalidated. The worker tags each
    /// event with the generation it was probing for, and `poll_probe` drops
    /// events from an older generation, so a superseded trial run can never
    /// write a stale verdict back into the ledger.
    generation: u64,
    /// Normal order of the current pass.
    queue: VecDeque<ProbeJob>,
    /// Codecs the user is waiting on right now (template switch, enqueue,
    /// snapshot edit). Picked before anything in `queue`.
    urgent: VecDeque<ProbeJob>,
    /// True while a worker thread is alive to drain this schedule.
    worker_active: bool,
}

impl ProbeSchedule {
    /// Replace everything with a fresh pass that visits every codec exactly
    /// once, `first` ahead of the rest. Returns that order for the UI ledger.
    fn start_pass(&mut self, first: VideoCodec, report_version: bool) -> Vec<VideoCodec> {
        self.generation = self.generation.wrapping_add(1);
        let mut order = Vec::with_capacity(VideoCodec::ALL.len());
        order.push(first);
        order.extend(VideoCodec::ALL.iter().copied().filter(|v| *v != first));
        self.queue = order
            .iter()
            .map(|v| ProbeJob { video: *v, report_version: report_version && *v == first })
            .collect();
        self.urgent.clear();
        order
    }

    /// Move a codec that is still waiting in this pass to the front. Codecs
    /// already urgent, already running or already finished are left alone, so
    /// one pass never trial-runs a codec twice.
    fn bump(&mut self, video: VideoCodec) {
        if self.urgent.iter().any(|j| j.video == video) {
            return;
        }
        if let Some(pos) = self.queue.iter().position(|j| j.video == video) {
            if let Some(job) = self.queue.remove(pos) {
                self.urgent.push_back(job);
            }
        }
    }

    /// Next job for the worker, tagged with the generation it belongs to.
    fn next_job(&mut self) -> Option<(u64, ProbeJob)> {
        let job = self.urgent.pop_front().or_else(|| self.queue.pop_front())?;
        Some((self.generation, job))
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }
}

fn lock_schedule(schedule: &Mutex<ProbeSchedule>) -> MutexGuard<'_, ProbeSchedule> {
    schedule.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ------------------------------------------------------------------ probe ledger

fn probe_state_in(availability: &[(&'static str, ProbeState)], key: &str) -> ProbeState {
    availability.iter().find(|(k, _)| *k == key).map(|(_, s)| *s).unwrap_or(ProbeState::Pending)
}

/// First available backend for `video` in fixed preference order.
fn preferred_backend_in(availability: &[(&'static str, ProbeState)], video: VideoCodec) -> Option<&'static str> {
    backends_for(video)
        .find(|b| probe_state_in(availability, b.key) == ProbeState::Available)
        .map(|b| b.key)
}

/// Record one real trial-run verdict. A newly usable backend may be
/// auto-selected only for the codec currently shown and only during an
/// ordinary first probe: a manual re-detect keeps the previous pick until
/// its whole pass finishes, so rows arriving one by one cannot take over.
/// If the selected backend is reported unusable, it stops being selected.
fn record_probe_verdict(
    availability: &mut [(&'static str, ProbeState)],
    selected_backend: &mut Option<&'static str>,
    template_video: VideoCodec,
    manual_reprobes: &[VideoCodec],
    key: &'static str,
    available: bool,
) {
    if let Some(slot) = availability.iter_mut().find(|(k, _)| *k == key) {
        slot.1 = if available { ProbeState::Available } else { ProbeState::Unavailable };
    }
    let Some(backend) = backend_by_key(key) else { return };
    if available {
        // Background results for another codec never hijack the selection.
        if backend.video == template_video && selected_backend.is_none() && !manual_reprobes.contains(&backend.video) {
            *selected_backend = Some(key);
        }
    } else if *selected_backend == Some(key) {
        *selected_backend = None;
    }
}

/// What should be selected once `video`'s pass is complete: the incumbent
/// if it still belongs to this codec and passed its fresh trial run, else
/// the first usable backend in preference order (or none).
fn settle_probe_selection(
    availability: &[(&'static str, ProbeState)],
    selected_backend: Option<&'static str>,
    video: VideoCodec,
) -> Option<&'static str> {
    if let Some(backend) = selected_backend.and_then(backend_by_key) {
        if backend.video == video && probe_state_in(availability, backend.key) == ProbeState::Available {
            return Some(backend.key);
        }
    }
    preferred_backend_in(availability, video)
}

#[derive(Clone, Debug)]
enum Action {
    AddFiles,
    AddFolder,
    LoadList,
    /// Empty the draft list only; sealed tasks and their outputs are untouched.
    ClearQueue,
    RemoveSelected,
    ClearSelection,
    Start,
    Stop,
    Pause,
    Resume,
    ToggleTheme,
    SetLang(Lang),
    /// Open the log window, or raise/focus it when it is already open.
    ShowLog,
    /// Open the small settings dialog from the header.
    ShowSettings,
    CloseSettings,
    /// Persisted preference for the system notice + bundled completion chime.
    SetNotifyOnSuccess(bool),
    /// Persisted chime loudness, one of 35 / 50 / 75 / 100.
    SetNotifyVolume(u8),
    /// Persisted interface magnification preset: standard / large / extra large.
    SetUiScale(UiScale),
    /// Persisted choice to add/remove our video-file Explorer verbs.
    SetContextMenu(bool),
    /// Persisted opt-in to expensive post-encode full-decode integrity checks.
    SetVerifyOutputIntegrity(bool),
    CopyLog,
    ClearLog,
    DismissNotice,
    OpenOutputFolder,
    ChooseOutput,
    ResetOutput,
    SelectBackend(&'static str),
    /// Run the real trial encodes again from the Acceleration heading.
    RedetectEncoders,
    SelectTemplate(&'static OutputTemplate),
    SetProResProfile(ProResProfile),
    SetQuality(Quality),
    SetResolution(Resolution),
    SetFileNameMode(FileNameMode),
    StepConcurrency(i64),
    /// Reveal the source file of a draft row.
    RevealSource(ItemId),
    CopyPath(String),
    CloseDialogCancel,
    CloseDialogQuit,
    StartUpdate,
    // ---- P0 additions.
    OpenTrim(ItemId),
    OpenSubtitles(ItemId),
    SetOutputContent(OutputContent),
    SetAudioFormat(AudioFormat),
    SetRemuxOnly(bool),
    SetLoudness(bool),
    /// Separate's "copy video stream only (fast)" switch. Independent of
    /// loudness and audio format, which continue to apply to the soundtrack.
    SetCopyVideoStream(bool),
    ToggleAdvanced,
    // ---- Task-model additions.
    SelectTaskKind(TaskKind),
    EnqueueTask,
    BeginEditTask(u64),
    UpdateTaskSnapshot,
    CancelEdit,
    DiscardEditConfirm,
    DiscardEditKeep,
    ToggleTaskChecked(u64),
    SetAllTasksChecked(bool),
    InvertTasksChecked,
    RemoveTask(u64),
    ClearTasks,
    MoveTask(u64, usize),
    MoveTaskBy(u64, i32),
    /// Reorder a clip inside the current ordered-merge draft.
    MoveDraftItem(ItemId, usize),
    ToggleDraftCollapsed,
    ToggleTasksCollapsed,
    ToggleTaskError(u64),
    ToggleTaskFiles(u64),
    SelectFailedInput(ItemId),
    RevealOutputPath(String),
    RerunFailedAsNewTask(u64),
    ClearDraftSoftSubtitles,
    /// Open the published output of a finished task from its in-place card.
    RevealTaskOutput(u64),
    TaskCardDoubleClicked(u64),
    ToggleTaskMenu,
}

#[derive(Clone, Copy)]
enum BtnKind {
    Secondary,
    Ghost,
    Tonal,
    Primary,
    Danger,
}

#[derive(Clone, Copy)]
enum Icon {
    Plus,
    Folder,
    List,
    Trash,
    Close,
    Play,
    Pause,
    Stop,
    Copy,
    Refresh,
    Pencil,
    Gear,
}

impl Icon {
    fn paint(self, p: &egui::Painter, rect: Rect, color: Color32, w: f32, _bg: Color32) {
        match self {
            Icon::Plus => icons::plus(p, rect, color, w),
            Icon::Folder => icons::folder(p, rect, color, w),
            Icon::List => icons::list(p, rect, color, w),
            Icon::Trash => icons::trash(p, rect, color, w),
            Icon::Close => icons::close(p, rect, color, w),
            Icon::Play => icons::play(p, rect, color, w),
            Icon::Pause => icons::pause(p, rect, color, w),
            Icon::Stop => icons::stop(p, rect, color, w),
            Icon::Copy => icons::copy(p, rect, color, w),
            Icon::Refresh => icons::refresh(p, rect, color, w),
            Icon::Pencil => icons::pencil(p, rect, color, w),
            Icon::Gear => icons::gear(p, rect, color, w),
        }
    }
}

// ------------------------------------------------------------------ helpers

fn system_language() -> Lang {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        let langid = unsafe { GetUserDefaultUILanguage() };
        return match langid & 0x03FF {
            0x04 => Lang::Zh,
            0x11 => Lang::Ja,
            _ => Lang::En,
        };
    }
    #[allow(unreachable_code)]
    Lang::En
}

fn clean_path(input: &str) -> String {
    let trimmed = input.trim().trim_matches('"');
    let mut s = trimmed.replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

fn norm_key(path: &str) -> String {
    path.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

fn parent_dir(path: &str) -> String {
    Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Case-insensitive natural order: numeric runs compare by value, not by
/// character, so `EP2` precedes `EP10` and `Season 2` precedes `Season 10`.
/// Uses only `std` and keeps a deterministic tiebreak on leading zeros.
fn natural_cmp(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let a = a.to_string_lossy().to_lowercase();
    let b = b.to_string_lossy().to_lowercase();
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    let mut zero_tie = Ordering::Equal;
    loop {
        match (ai.peek(), bi.peek()) {
            (None, None) => return zero_tie.then_with(|| a.cmp(&b)),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&ac), Some(&bc)) => {
                if ac.is_ascii_digit() && bc.is_ascii_digit() {
                    let mut da = String::new();
                    let mut db = String::new();
                    while let Some(&c) = ai.peek() {
                        if c.is_ascii_digit() { da.push(c); ai.next(); } else { break; }
                    }
                    while let Some(&c) = bi.peek() {
                        if c.is_ascii_digit() { db.push(c); bi.next(); } else { break; }
                    }
                    let na = da.trim_start_matches('0');
                    let nb = db.trim_start_matches('0');
                    let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    if zero_tie == Ordering::Equal && da.len() != db.len() {
                        zero_tie = da.len().cmp(&db.len());
                    }
                } else {
                    let ord = ac.cmp(&bc);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
}

fn walk_videos(folder: &Path, out: &mut Vec<String>, depth: usize, visited: &mut HashSet<PathBuf>) {
    if depth > 32 {
        return;
    }
    if let Ok(canon) = std::fs::canonicalize(folder) {
        if !visited.insert(canon) {
            return;
        }
    }
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut files: Vec<PathBuf> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        } else {
            files.push(path);
        }
    }
    files.sort_by(|a, b| natural_cmp(&a.file_name().unwrap_or_default(), &b.file_name().unwrap_or_default()));
    for file in files {
        if naming::is_video_path(&file) {
            out.push(file.to_string_lossy().into_owned());
        }
    }
    dirs.sort_by(|a, b| natural_cmp(&a.file_name().unwrap_or_default(), &b.file_name().unwrap_or_default()));
    for dir in dirs {
        walk_videos(&dir, out, depth + 1, visited);
    }
}

fn videos_in_folder(folder: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    walk_videos(Path::new(folder), &mut out, 0, &mut visited);
    out
}

/// Decode a `list.txt` with UTF-8 / UTF-16 BOM support. Unrecognised plain
/// bytes are refused rather than lossily mangled into nonexistent filenames.
fn decode_list_text(bytes: &[u8]) -> Result<String, ()> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let words: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return Ok(String::from_utf16_lossy(&words));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let words: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return Ok(String::from_utf16_lossy(&words));
    }
    let text = String::from_utf8(bytes.to_vec()).map_err(|_| ())?;
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

fn with_alpha(c: Color32, a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (a.clamp(0.0, 1.0) * 255.0) as u8)
}

/// Maximum label width inside a custom button, keeping at least 8 px padding
/// on each side and room for the leading icon.
fn button_text_budget(rect_w: f32, has_icon: bool) -> f32 {
    (rect_w - if has_icon { 15.0 + 7.0 } else { 0.0 } - 16.0).max(0.0)
}

/// Shared activation test for custom `ui.interact` controls: pointer click or
/// Enter/Space while that exact control holds keyboard focus.
fn clicked_or_key(ui: &Ui, r: &egui::Response, enabled: bool) -> bool {
    // AccessKit's Toggle/SelectionItem/Invoke requests arrive as a synthetic
    // click on click-sensed widgets; it feeds this same pointer/keyboard path.
    enabled && (r.clicked() || (r.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space))))
}

// ------------------------------------------------------------------ app

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct AddReport {
    added: usize,
    duplicates: usize,
    skipped_unsupported: usize,
}

pub struct ConverterApp {
    lang: Lang,
    theme: ThemeKind,
    pal: Palette,

    output_text: String,
    concurrency: i64,
    /// User preference, on by default and persisted across launches: after a
    /// task finishes with every file published, show a desktop notification
    /// and play the bundled completion chime. Failures and cancellation never
    /// use the success notification.
    notify_on_success: bool,
    /// Completion-chime volume percent: always one of 35, 50, 75 or 100.
    notify_volume: u8,
    /// Interface magnification preset, persisted independently of task recipes.
    /// Applied as egui's whole-interface zoom so typography and painted chrome
    /// enlarge as one system.
    ui_scale: UiScale,
    /// Whether Explorer's video right-click menu includes our verb. Persisted;
    /// the registry is synchronised with `exe` whenever this changes or the
    /// app launches, so a moved/updated executable never leaves a stale path.
    context_menu_enabled: bool,
    /// Whether finished outputs are fully decoded again to count every video
    /// frame and audio sample. Off by default; changing it affects the next
    /// task dispatched, never the running batch's already latched job.
    verify_output_integrity: bool,
    /// Receiver for paths forwarded by other right-click invocations. One
    /// Explorer selection may start several processes; all but this window's
    /// owner hand off and exit.
    shell_inbox: Option<shell_integration::ShellInbox>,
    /// Native resize/min-size hand-off for a just-changed magnification.
    scale_resize: Option<PendingScaleResize>,
    /// Whether the compact settings dialog opened from the header is visible.
    settings_dialog: bool,
    /// Desktop success-notification sink (title, body, volume percent).
    /// Injectable so unit tests can assert exactly when it fires without
    /// showing toasts or playing audio.
    notify_success: fn(&str, &str, u8) -> bool,
    /// Plays one audible preview at the newly selected chime volume. Separate
    /// from the success sink so unit tests can observe volume changes without
    /// producing sound, and so changing volume previews even while the master
    /// success-notification switch is off.
    play_sound_preview: fn(u8) -> bool,
    quality: Quality,
    /// Target-size mode (session draft only, frozen into tasks on enqueue).
    /// `Some` means the editable size field has been changed and video is
    /// encoded to fit that many MiB instead of using `quality`. The text is
    /// kept separately so the input is not reformatted while typing.
    target_size_mb: Option<u32>,
    target_size_text: String,
    /// Ordered-merge draft mode. It is an ordinary editable draft: choosing
    /// Merge only switches the kind, files still arrive through Add Files /
    /// drop, the sidebar stays live and the normal Add to Queue action seals
    /// the ordered inputs as one task.
    draft_merge: bool,
    /// Draft-row drag reorder in merge mode; per-file extras follow by id.
    drag_draft: Option<ItemId>,
    drag_draft_insert: Option<usize>,
    /// Background real-sample size estimator for the draft's grey starting
    /// suggestion. Owns at most one short trial encoder; never persists.
    estimator: SampleEstimator,
    resolution: Resolution,
    /// Current filename mode of this draft. When Original is chosen while any
    /// unfinished source shares the output folder it is switched to
    /// RandomSuffix; Original becomes selectable again once the conflict
    /// clears. A new task always starts again as Original.
    file_name_mode: FileNameMode,
    /// Editable literal name for the Custom filename choice. Until the user
    /// edits it, this mirrors the first draft file's sanitized main name.
    /// Neither this text nor the Custom choice is ever remembered in settings;
    /// both reset with every fresh task draft.
    custom_name: String,
    custom_name_dirty: bool,
    /// Selected built-in output template for this session. Restarting the app
    /// always starts again from the product default (H.264 MP4).
    template: &'static OutputTemplate,
    /// Remembered ProRes profile. Ignored by lossy codecs, which use `quality`.
    prores_profile: ProResProfile,
    // ---- P0 batch-level choices (persisted, latched when Start is pressed).
    output_content: OutputContent,
    audio_format: AudioFormat,
    remux_only: bool,
    loudness: bool,
    /// Draft/snapshot choice for Separate's fast picture path. Fresh drafts
    /// default to on; video encoding options keep their values for when it is off.
    copy_video_stream: bool,
    /// Whether the sidebar's secondary "附加处理" tray shows its controls.
    advanced_open: bool,
    /// Per-file trim and external subtitle choices, keyed by stable queue id.
    extras: HashMap<ItemId, TaskExtras>,
    /// Focused 剪辑 window. It owns the only live libmpv engine; closing or
    /// dropping this Option destroys mpv and releases the DLL.
    trim_dialog: Option<TrimDialog>,
    /// Per-file soft subtitle and embedded extraction panel.
    subtitle_dialog: Option<SubtitleDialog>,
    /// Background embedded-subtitle extraction, independent of the panel so
    /// closing it never loses a completion report.
    extraction_rx: Option<Receiver<ExtractionDone>>,
    extracting_label: Option<String>,
    /// Whether the template picker popup is open.
    template_menu_open: bool,
    /// Keyboard/hover highlight inside the open template picker, indexing
    /// `OUTPUT_TEMPLATES`.
    template_menu_highlight: usize,

    availability: Vec<(&'static str, ProbeState)>,
    selected_backend: Option<&'static str>,
    /// Codecs enrolled in the current real-trial pass (queued, running or
    /// finished). Every codec is enrolled at launch; verdicts stay cached in
    /// `availability` for the whole session until a manual re-detect replaces
    /// them with a fresh pass.
    probe_started: Vec<VideoCodec>,
    probe_done: Vec<VideoCodec>,
    /// Codecs whose encoders are being re-tested by hand. Their current
    /// selection is kept while rows return to "Checking…" and is only
    /// re-picked once every backend has reported, so an in-flight refresh
    /// cannot hijack the user's choice or fall back too early.
    manual_reprobes: Vec<VideoCodec>,
    /// Plan shared with the single background probe worker.
    probe_schedule: Arc<Mutex<ProbeSchedule>>,
    probe_tx: mpsc::Sender<ProbeEvent>,
    probe_rx: Receiver<ProbeEvent>,
    ffmpeg_cmd: String,
    ffmpeg_source: FfmpegSource,

    /// Draft file list (the current new-task draft, or the working copy while
    /// editing a task snapshot). Pressing Start never takes items from here.
    queue: Vec<FileItem>,
    /// Sealed task queue. Each task owns an immutable parameter snapshot.
    tasks: TaskQueue,
    /// Active snapshot-edit working copy, if any.
    editing: Option<EditSession>,
    /// Ask before discarding dirty snapshot edits.
    discard_edit_dialog: bool,
    /// Ask before re-running a completed task without any parameter changes.
    confirm_rerun_dialog: bool,
    /// Ask before clearing all task records from the UI.
    clear_tasks_dialog: bool,
    /// Deferred freeze when the user pressed Start before the backend probe
    /// produced a confirmed usable encoder: `(auto_start, video_codec)`.
    pending_seal_after_probe: Option<(bool, VideoCodec)>,
    /// Final per-file outcomes of sealed tasks, keyed by stable task id. A
    /// completed task keeps its slot in `tasks`; this map only carries the
    /// detail (published path, raw failure) the card needs for its status,
    /// inline error and output shortcut. Interrupted tasks keep the files
    /// that finished before the stop here until the remainder is run.
    task_results: HashMap<u64, Vec<FileItem>>,
    /// Files of the task currently being encoded.
    active_items: Vec<FileItem>,
    lifecycle: Lifecycle,
    run_info: Option<RunInfo>,
    next_item_id: ItemId,
    selected: HashSet<usize>,
    focus_idx: Option<usize>,
    anchor_idx: Option<usize>,
    preview_dirty: bool,
    scroll_to_idx: Option<usize>,

    // Task queue UI state.
    task_menu_open: bool,
    task_menu_highlight: usize,
    draft_collapsed: bool,
    tasks_collapsed: bool,
    task_error_open: Option<u64>,
    /// Which task's per-file detail drawer is expanded (mutually exclusive
    /// with `task_error_open` to keep the outer scroll viewport predictable).
    task_files_open: Option<u64>,
    task_files_reveal: HashMap<u64, f32>,
    /// Selected failure inside the multi-failure error panel.
    selected_failed_input: Option<ItemId>,
    task_focus: Option<u64>,
    task_enter: Option<(u64, Instant)>,
    task_flash: Option<(u64, Instant)>,
    scroll_task_to: Option<u64>,
    drag_task: Option<u64>,
    drag_insert: Option<usize>,
    transport_anim: f32,
    /// Last frame delta, so controls drawn deep in the sidebar can advance
    /// their own thumbs against their measured cell geometry.
    frame_dt: f32,
    seg_anim: SegmentAnimations,
    /// Per-task checkbox fill/check-stroke progress (0 unselected, 1 checked).
    task_check_anim: HashMap<u64, f32>,
    /// Per-task inline error panel reveal progress.
    error_reveal: HashMap<u64, f32>,
    /// Start instants of the one-shot warning-badge shake.
    task_alerts: HashMap<u64, Instant>,
    control_anim: ControlAnim,

    batch: Option<BatchRun>,
    worker_rx: Option<Receiver<WorkerEvent>>,
    next_batch_id: u64,
    completion: Option<Completion>,
    exit_after_stop: bool,
    close_dialog: bool,

    log: Vec<LogLine>,
    /// Whether the separate native log window should be shown. Closing that
    /// window only clears this flag; the buffer stays here and the main header
    /// button opens a fresh window on the same history.
    log_window_open: bool,
    /// Raise/activate the freshly created log window on the next pass.
    log_focus_pending: bool,
    /// Native title-bar theme last applied to the log window, so light/dark
    /// switches reach the secondary HWND too.
    log_native_theme: Option<ThemeKind>,
    /// Follow the newest entry while the reader is at the bottom.
    log_stick: bool,
    has_errors: bool,
    copied_at: Option<Instant>,

    notice: Option<Notice>,
    status_text: String,
    output_dirty_at: Option<Instant>,
    last_frame: f64,
    /// Last observed normal (not minimized, maximized or fullscreen) inner
    /// size of the main window in logical points. Saved as a launch preference;
    /// its x/y position is never saved because each launch is centered.
    window_size: Option<[f32; 2]>,
    /// Size last written to the settings file, so a resize that settles on the
    /// already-saved geometry does not rewrite it again.
    saved_window_size: Option<[f32; 2]>,
    /// The one per-user settings file this window may write. `new` resolves
    /// the real path once; headless unit apps built by `from_saved` get `None`
    /// so exercising UI actions can never touch the operator's real profile.
    /// Preferences are always written one key at a time through
    /// `persist_preference`, never rebuilt from the live working copy.
    settings_file: Option<PathBuf>,
    /// Trailing-edge debounce after the latest resize. The window is saved
    /// once resizing pauses, and immediately on close if it happens sooner.
    window_resize_due: Option<Instant>,
    /// Countdown to the one-shot startup centering against the real decorated
    /// outer rect. Only armed by `new` for a real native viewport; headless
    /// unit apps leave it at zero. A value above one waits one extra frame so
    /// viewport geometry is reported at the committed launch zoom instead of
    /// the native zoom used to create the window.
    center_on_startup: u8,
    /// When to re-send the saved native window theme after launch.
    theme_sync_at: Option<Instant>,

    // Self-update: one static-feed check at launch, then optional one-click install.
    update_phase: UpdatePhase,
    update_rx: Option<Receiver<UpdaterEvent>>,
    update_manifest: Option<ReleaseManifest>,
    update_failure: Option<UpdateFailure>,
    update_check_error: Option<String>,
    /// Present only in the freshly relaunched process: the hand-off report.
    update_report: Option<UpdateReport>,
    /// Opens a folder in the system file manager. A function pointer keeps the
    /// card click path testable without launching Explorer from unit tests.
    open_folder: fn(&str),
    /// Reveals one file (selected) in Explorer, whether it is a draft source
    /// or a published result. Injectable for the same reason as `open_folder`.
    reveal_result: fn(&str),
}

impl ConverterApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial_paths: Vec<String>,
        update_report_path: Option<PathBuf>,
        shell_inbox: Option<shell_integration::ShellInbox>,
        opened_from_shell: bool,
    ) -> Self {
        let restored_report = update_report_path
            .as_deref()
            .and_then(update::take_update_report)
            .filter(|r| r.to == update::CURRENT_VERSION);
        let saved = settings::SavedState::load();
        let lang = saved.language.as_deref().and_then(Lang::from_key).unwrap_or_else(system_language);
        let th = saved.theme.as_deref().and_then(ThemeKind::from_key).unwrap_or(ThemeKind::Dark);
        let ctx = &cc.egui_ctx;
        // Apply the remembered magnification before the first frame and make
        // the three settings presets the single source of truth: egui's own
        // Ctrl+/Ctrl- path would otherwise desynchronise the visible choice.
        ctx.set_zoom_factor(saved.ui_scale.factor());
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        theme::install_fonts(ctx, lang);
        theme::install_style(ctx, th);
        ctx.send_viewport_cmd(ViewportCommand::SetTheme(match th {
            ThemeKind::Dark => egui::SystemTheme::Dark,
            ThemeKind::Light => egui::SystemTheme::Light,
        }));

        let (ffmpeg_cmd, ffmpeg_source) = ffmpeg::resolve_ffmpeg();
        let mut app = Self::from_saved(saved, ffmpeg_cmd, ffmpeg_source, restored_report, lang, th);
        app.settings_file = settings::settings_path();
        app.center_on_startup = 2;
        if let Some(inbox) = shell_inbox {
            let mut hwnd = None;
            #[cfg(target_os = "windows")]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(handle) = cc.window_handle() {
                    if let RawWindowHandle::Win32(native) = handle.as_raw() {
                        hwnd = Some(native.hwnd.get());
                    }
                }
            }
            inbox.attach_repaint(ctx, hwnd);
            app.shell_inbox = Some(inbox);
        }
        // Sync the persisted preference with the registry on every launch.
        // Enabling points every video verb at this executable; disabling
        // removes only our own keys (and cleans up after a moved portable exe).
        if let Ok(exe) = std::env::current_exe() {
            if let Err(err) = shell_integration::sync_context_menu(&exe, app.context_menu_enabled) {
                app.log(format!("Right-click menu: {err}"), LogTone::Bad);
            }
        }
        app.log_ffmpeg_source();
        // Real trial runs for every codec start right after launch, the
        // restored template's codec first (H.264/AVC on a fresh config). One
        // background worker runs them sequentially, so the first frame is
        // never blocked; verdicts stay cached for the session and switching
        // templates later does not test again.
        let startup_video = app.template.video;
        app.start_probe_pass(startup_video, true);
        app.start_update_check();
        update::cleanup_old_binaries();
        update::cleanup_stale_staging();
        // Paused encoders live only in memory. There is deliberately no
        // session restore: an unfinished batch does not survive quitting.
        if !initial_paths.is_empty() {
            if opened_from_shell {
                app.handle_shell_open_paths(initial_paths);
            } else {
                app.handle_initial_paths(initial_paths);
            }
        }
        let cs = app.current_params().control_state();
        app.control_anim.snap(&cs);
        app
    }

    /// Pure state construction shared by `new` and headless UI-state tests.
    fn from_saved(
        saved: settings::SavedState,
        ffmpeg_cmd: String,
        ffmpeg_source: FfmpegSource,
        restored_report: Option<UpdateReport>,
        lang: Lang,
        th: ThemeKind,
    ) -> Self {
        let (probe_tx, probe_rx) = mpsc::channel();
        ConverterApp {
            lang,
            theme: th,
            pal: theme::palette(th),
            output_text: saved.output_dir.clone(),
            concurrency: saved.concurrency,
            notify_on_success: saved.notify_on_success,
            notify_volume: notifications::normalize_volume(saved.notify_volume),
            ui_scale: saved.ui_scale,
            context_menu_enabled: saved.context_menu_enabled,
            verify_output_integrity: saved.verify_output_integrity,
            shell_inbox: None,
            scale_resize: None,
            settings_dialog: false,
            notify_success: notifications::notify_task_success,
            play_sound_preview: notifications::play_completion_sound,
            // Every launch opens a fresh task draft with product defaults.
            // Recipe choices only live on this session's draft and snapshots.
            quality: Quality::DEFAULT,
            target_size_mb: None,
            target_size_text: String::new(),
            draft_merge: false,
            drag_draft: None,
            drag_draft_insert: None,
            estimator: SampleEstimator::new(),
            resolution: Resolution::DEFAULT,
            file_name_mode: FileNameMode::DEFAULT,
            custom_name: String::new(),
            custom_name_dirty: false,
            template: default_template(),
            prores_profile: ProResProfile::DEFAULT,
            output_content: OutputContent::DEFAULT,
            audio_format: AudioFormat::DEFAULT,
            remux_only: false,
            loudness: false,
            copy_video_stream: true,
            advanced_open: false,
            extras: HashMap::new(),
            trim_dialog: None,
            subtitle_dialog: None,
            extraction_rx: None,
            extracting_label: None,
            template_menu_open: false,
            template_menu_highlight: 0,
            availability: ALL_BACKENDS.iter().map(|b| (b.key, ProbeState::Pending)).collect(),
            selected_backend: None,
            probe_started: Vec::new(),
            probe_done: Vec::new(),
            manual_reprobes: Vec::new(),
            probe_schedule: Arc::new(Mutex::new(ProbeSchedule::default())),
            probe_tx,
            probe_rx,
            ffmpeg_cmd,
            ffmpeg_source,
            queue: Vec::new(),
            tasks: TaskQueue::new(1, 1),
            editing: None,
            discard_edit_dialog: false,
            confirm_rerun_dialog: false,
            clear_tasks_dialog: false,
            pending_seal_after_probe: None,
            task_results: HashMap::new(),
            active_items: Vec::new(),
            lifecycle: Lifecycle::Stopped,
            run_info: None,
            next_item_id: 1,
            selected: HashSet::new(),
            focus_idx: None,
            anchor_idx: None,
            preview_dirty: false,
            scroll_to_idx: None,
            task_menu_open: false,
            task_menu_highlight: 0,
            draft_collapsed: false,
            tasks_collapsed: true,
            task_error_open: None,
            task_files_open: None,
            task_files_reveal: HashMap::new(),
            selected_failed_input: None,
            task_focus: None,
            task_enter: None,
            task_flash: None,
            scroll_task_to: None,
            drag_task: None,
            drag_insert: None,
            transport_anim: 0.0,
            frame_dt: 1.0 / 60.0,
            seg_anim: SegmentAnimations::default(),
            task_check_anim: HashMap::new(),
            error_reveal: HashMap::new(),
            task_alerts: HashMap::new(),
            control_anim: ControlAnim::new(true),
            batch: None,
            worker_rx: None,
            next_batch_id: 1,
            completion: None,
            exit_after_stop: false,
            close_dialog: false,
            log: Vec::new(),
            log_window_open: false,
            log_focus_pending: false,
            log_native_theme: None,
            log_stick: true,
            has_errors: false,
            copied_at: None,
            notice: None,
            status_text: tr(lang, "ready").to_string(),
            output_dirty_at: None,
            last_frame: 0.0,
            window_size: saved.window_size,
            saved_window_size: saved.window_size,
            settings_file: None,
            window_resize_due: None,
            center_on_startup: 0,
            theme_sync_at: Some(Instant::now()),
            update_phase: UpdatePhase::Idle,
            update_rx: None,
            update_manifest: None,
            update_failure: None,
            update_check_error: None,
            update_report: restored_report,
            open_folder: explorer::open_folder,
            reveal_result: explorer::open_in_explorer,
        }
    }

    fn t(&self, key: &str) -> &'static str {
        tr(self.lang, key)
    }

    fn log(&mut self, text: String, tone: LogTone) {
        if self.log.len() > 4000 {
            let drop = self.log.len() - 3000;
            self.log.drain(0..drop);
        }
        if tone == LogTone::Bad {
            self.has_errors = true;
        }
        self.log.push(LogLine { stamp: local_clock(), text, tone });
        // A new entry is a reason to follow the tail if the window is open;
        // when it is closed, reopening starts at the bottom.
        if self.log_window_open {
            self.log_stick = true;
        }
    }

    fn log_normal(&mut self, text: impl Into<String>) {
        self.log(text.into(), LogTone::Normal);
    }

    /// The only way this window changes the settings file: one validated
    /// preference, one key. It never reads any other live field, so recipe
    /// choices and a snapshot's sidebar working copy cannot ride along.
    fn persist_preference(&mut self, preference: settings::Preference) -> bool {
        let Some(path) = self.settings_file.as_deref() else { return true };
        settings::save_preference(path, preference)
    }

    /// Persist the settled window size. Geometry is independent of any task
    /// working copy, so this is valid in draft mode and while editing.
    fn persist_window_size(&mut self) {
        let Some(size) = self.window_size else { return };
        if self.saved_window_size == Some(size) {
            return;
        }
        if self.persist_preference(settings::Preference::WindowSize(size)) {
            self.saved_window_size = Some(size);
        }
    }

    /// Persist the typed output folder only when the sidebar is the real
    /// draft. During a snapshot edit that field belongs to the task working
    /// copy and must not overwrite the user's saved destination.
    fn flush_output_dir_preference(&mut self) {
        self.output_dirty_at = None;
        if self.editing.is_some() {
            return;
        }
        let dir = self.output_text.trim().to_string();
        let _ = self.persist_preference(settings::Preference::OutputDir(dir));
    }

    /// Write preferences whose values are only observed/debounced (window
    /// geometry, typed output folder) before exiting or finishing a batch.
    fn flush_pending_preferences(&mut self) {
        self.persist_window_size();
        self.flush_output_dir_preference();
    }

    /// Apply a user-selected chime volume. Only the four offered steps can be
    /// chosen; choosing the already-active level is not an adjustment and stays
    /// silent. A real change updates the preference, then plays exactly one
    /// preview at that level even if the master success-notification switch is
    /// off. `persist` is false only for deterministic unit tests of the state
    /// transition and preview callback.
    fn set_notify_volume(&mut self, percent: u8, persist: bool) -> bool {
        if !notifications::VOLUME_STEPS.contains(&percent) || self.notify_volume == percent {
            return false;
        }
        self.notify_volume = percent;
        if persist {
            // Sound choice is independent of the sidebar working copy.
            let _ = self.persist_preference(settings::Preference::NotifyVolume(percent));
        }
        let play_preview = self.play_sound_preview;
        let _ = play_preview(percent);
        true
    }

    /// Preferred workspace size for enlarging magnification. `window_size`
    /// is the last settled normal window size in the outgoing zoom's points;
    /// using it instead of a mid-transition frame prevents repeated clicks
    /// from compounding a temporary size.
    fn magnification_target(&self, ctx: &egui::Context, old_factor: f32, new_factor: f32) -> Option<[f32; 2]> {
        let work_area = platform::primary_work_area_native()?;
        let (current, on_primary) = ctx.input(|i| {
            let vp = i.viewport();
            let normal = vp.minimized != Some(true) && vp.maximized != Some(true) && vp.fullscreen != Some(true);
            if !normal {
                return (None, false);
            }
            let current = self.window_size.or_else(|| vp.inner_rect.map(|r| [r.width(), r.height()]));
            // Only a window living on the primary display is grown/recentered
            // here. A window on another monitor keeps its position and simply
            // lets the content reflow rather than jumping screens on a zoom.
            let bounds_ok = vp.outer_rect.is_some_and(|r| {
                let right = (work_area[0] + work_area[2]) / old_factor;
                let bottom = (work_area[1] + work_area[3]) / old_factor;
                r.min.x >= work_area[0] / old_factor && r.min.x < right && r.min.y >= work_area[1] / old_factor && r.min.y < bottom
            });
            (current, bounds_ok)
        });
        if !on_primary {
            return None;
        }
        magnified_window_target(current?, Some([work_area[2], work_area[3]]), old_factor, new_factor)
    }

    /// Finish applying a magnification change. Egui commits the new zoom at
    /// the start of the next pass; only then can ViewportCommand::InnerSize be
    /// expressed in the new points and converted to the intended physical
    /// pixels. While the native resize is in flight, window-size observation
    /// pauses so the transient smaller logical rect is never saved.
    fn commit_ui_scale(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.scale_resize else { return };
        let wanted = self.ui_scale.factor();
        if (ctx.zoom_factor() - wanted).abs() > 0.001 {
            // First pass after the click still reports the outgoing zoom.
            ctx.request_repaint();
            return;
        }
        if pending.sent_at.is_none() {
            // Min size is specified in effective egui points and converted by
            // egui-winit with the new zoom, so the workspace floor stays the
            // same size relative to the magnified interface.
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(vec2(
                settings::MIN_WINDOW_SIZE[0],
                settings::MIN_WINDOW_SIZE[1],
            )));
            if let Some([w, h]) = pending.target {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(w, h)));
            }
            if let Some(state) = self.scale_resize.as_mut() {
                state.sent_at = Some(Instant::now());
            }
            // A zoom-out or maximized window has no size request to wait for.
            if pending.target.is_none() {
                self.scale_resize = None;
            }
            ctx.request_repaint();
            return;
        }
        const ACK_TIMEOUT: Duration = Duration::from_millis(450);
        let elapsed = pending.sent_at.map(|at| at.elapsed()).unwrap_or_default();
        let reached = pending.target.is_some_and(|[tw, th]| {
            ctx.input(|i| {
                i.viewport()
                    .inner_rect
                    .is_some_and(|r| (r.width() - tw).abs() <= 2.0 && (r.height() - th).abs() <= 2.0)
            })
        });
        if reached || elapsed >= ACK_TIMEOUT {
            if pending.target.is_some() {
                // The grow was anchored at the old top-left, which would push
                // the bottom/right through the taskbar or off-screen. Center
                // the larger outer frame inside the real work area.
                self.recenter_magnified_window(ctx);
            }
            // Let the next lines observe the settled native rect. If the OS
            // clamped tighter than requested, that real size becomes the new
            // remembered workspace instead of the requested ideal.
            self.scale_resize = None;
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// Bring a window enlarged on the primary display back inside the usable
    /// area. A window on another monitor, or with no primary work-area metric,
    /// is left exactly where the user put it.
    fn recenter_magnified_window(&self, ctx: &egui::Context) {
        let zoom = ctx.zoom_factor();
        if zoom <= 1.0 {
            return;
        }
        let Some(work_area) = platform::primary_work_area_native() else { return };
        let (outer, monitor) = ctx.input(|i| {
            let vp = i.viewport();
            (vp.outer_rect, vp.monitor_size)
        });
        let (Some(outer), Some(monitor)) = (outer, monitor) else { return };
        // On a secondary display outer.min is outside this primary monitor's
        // [0, monitor_size) egui-point range; only reposition our own primary.
        let on_primary = outer.min.x >= 0.0 && outer.min.y >= 0.0 && outer.min.x < monitor.x && outer.min.y < monitor.y;
        if !on_primary {
            return;
        }
        if let Some(pos) = centered_in_work_area(work_area, zoom, outer.size()) {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
        }
    }

    /// Follow the native window's inner rect. Only a normal (restored, not
    /// maximized/minimized/fullscreen) geometry is a size preference. Changes
    /// are debounced so dragging a window edge does not write the settings file
    /// on every frame; closing before the timer fires saves immediately through
    /// `persist_window_size`, which already sees this frame's latest `window_size`.
    fn observe_window_size(&mut self, ctx: &egui::Context) {
        const RESIZE_SETTLE: Duration = Duration::from_millis(320);
        let observed = ctx.input(|i| {
            let vp = i.viewport();
            let normal = vp.minimized != Some(true) && vp.maximized != Some(true) && vp.fullscreen != Some(true);
            if normal { vp.inner_rect.map(|r| [r.width(), r.height()]) } else { None }
        });
        let Some(size) = observed.and_then(|[w, h]| settings::normalize_window_size(w, h)) else { return };
        if self.window_size == Some(size) {
            return;
        }
        self.window_size = Some(size);
        self.window_resize_due = Some(Instant::now() + RESIZE_SETTLE);
        ctx.request_repaint_after(RESIZE_SETTLE);
    }

    fn poll_window_size(&mut self, ctx: &egui::Context) {
        let Some(due) = self.window_resize_due else { return };
        let now = Instant::now();
        if now >= due {
            self.window_resize_due = None;
            self.persist_window_size();
        } else {
            ctx.request_repaint_after(due - now);
        }
    }

    /// At launch only, move the still-hidden window from eframe's approximate
    /// inner-rect placement to a true outer-rect center on its monitor. The
    /// size was already chosen before window creation (saved preference or
    /// first-run default), so restoring the size and centering are independent:
    /// resizing later never moves the window, and moving it never changes what
    /// is saved. The command is sent only once, before eframe shows the window.
    fn center_window_once(&mut self, ctx: &egui::Context) {
        if self.center_on_startup == 0 {
            return;
        }
        if self.center_on_startup > 1 {
            // First pass still carries geometry measured with the window's
            // creation zoom (1.0). Wait until winit reports it with the
            // committed launch zoom before converting work-area units.
            self.center_on_startup -= 1;
            ctx.request_repaint();
            return;
        }
        let geometry = ctx.input(|i| {
            let vp = i.viewport();
            let abnormal = vp.minimized == Some(true) || vp.maximized == Some(true) || vp.fullscreen == Some(true);
            (vp.monitor_size, vp.outer_rect.map(|r| r.size()), abnormal)
        });
        match geometry {
            (monitor, outer, false) => {
                let (Some(monitor), Some(outer)) = (monitor, outer) else {
                    // Geometry is not available on the very first pass: keep
                    // the one-shot armed and make sure another pass comes.
                    ctx.request_repaint();
                    return;
                };
                let zoom = ctx.zoom_factor();
                // Standard keeps its historical full-monitor centering.
                // Enlarged interfaces are centered in the usable work area so
                // the grown bottom edge never hides behind the taskbar.
                let centered = if zoom > 1.0 {
                    platform::primary_work_area_native()
                        .and_then(|area| centered_in_work_area(area, zoom, outer))
                        .or_else(|| centered_outer_position(monitor, outer))
                } else {
                    centered_outer_position(monitor, outer)
                };
                if let Some(pos) = centered {
                    ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
                }
                self.center_on_startup = 0;
            }
            // Never fight an OS start state such as minimized or maximized.
            (_, _, true) => self.center_on_startup = 0,
        }
    }

    fn is_busy(&self) -> bool {
        self.batch.is_some() || self.lifecycle != Lifecycle::Stopped
    }

    /// Fresh custom-name text derived from the first draft file (empty when
    /// there is no file yet). The field mirrors this until the user edits it.
    fn default_custom_name(&self) -> String {
        naming::default_custom_base(self.queue.first().map(|f| f.path.as_str()))
    }

    /// Reset filename configuration for a brand-new task draft. Custom text is
    /// intentionally absent from saved settings and snapshots of old tasks.
    fn reset_draft_naming(&mut self) {
        self.file_name_mode = FileNameMode::Original;
        self.custom_name.clear();
        self.custom_name_dirty = false;
    }

    /// The raw target-size field is authoritative for target mode. Empty means
    /// "not using a cap"; a valid whole number in range becomes the active cap;
    /// anything else leaves target mode off and is surfaced inline as an error
    /// (and refuses to seal a task) instead of being coerced or applied as a
    /// gigantic value. The previous valid cap is never silently left in force.
    fn on_target_size_text_changed(&mut self, raw: String) {
        self.target_size_text = raw;
        self.preview_dirty = true;
        let previous = self.target_size_mb.take();
        match target_size::parse_target_mib(&self.target_size_text) {
            Ok(value) => {
                self.target_size_mb = Some(value);
                self.notice = None;
                if previous.is_none() {
                    let line = tf(self.lang, "target_size_on_log", &[("size", &value.to_string())]);
                    self.log_normal(line);
                }
            }
            Err(TargetSizeInputError::Empty) => {
                if !self.target_size_text.is_empty() {
                    self.target_size_text.clear();
                }
                if previous.is_some() {
                    self.log_normal(tr(self.lang, "log_target_size_cleared").to_string());
                }
            }
            Err(_) => {
                // Invalid text switches target mode off. The visible inline
                // error and blocked enqueue make that explicit.
                if previous.is_some() {
                    self.log_normal(tr(self.lang, "log_target_size_cleared").to_string());
                }
            }
        }
    }

    /// A non-empty invalid target field currently blocks sealing/updating a
    /// task. An empty field simply means normal quality-tier encoding.
    fn target_size_input_error(&self) -> Option<TargetSizeInputError> {
        if self.target_size_mb.is_some() || self.target_size_text.is_empty() {
            return None;
        }
        target_size::parse_target_mib(&self.target_size_text).err().filter(|e| *e != TargetSizeInputError::Empty)
    }

    fn target_size_error_text(&self, err: TargetSizeInputError) -> &'static str {
        match err {
            TargetSizeInputError::Empty => "",
            TargetSizeInputError::NotWholeNumber => self.t("target_size_err_number"),
            TargetSizeInputError::TooSmall => self.t("target_size_err_small"),
            TargetSizeInputError::TooLarge => self.t("target_size_err_large"),
        }
    }

    /// Refuse to enqueue or update a snapshot while the target field shows an
    /// invalid value. Returns true when a warning notice was raised.
    fn reject_invalid_target_size(&mut self) -> bool {
        let Some(err) = self.target_size_input_error() else { return false };
        let body = self.target_size_error_text(err);
        self.set_notice(NoticeKind::Warn, self.t("target_size_invalid_title").into(), body.into());
        true
    }

    fn now_params(&self) -> TaskParams {
        let template = self.template;
        let custom_name = if self.file_name_mode == FileNameMode::Custom {
            let typed = if self.custom_name_dirty {
                self.custom_name.clone()
            } else {
                self.default_custom_name()
            };
            let sources: Vec<String> = self.queue.iter().map(|f| f.path.clone()).collect();
            naming::resolved_custom_base(&typed, &sources)
        } else {
            String::new()
        };
        let backend_key = if self.remux_only || self.output_content == OutputContent::AudioOnly {
            first_backend_for(template.video).key.to_string()
        } else {
            // Copy-mode snapshots keep the draft's real backend choice too.
            // prepare_batch ignores it and never validates/launches a video
            // encoder while copying; keeping it means turning copy OFF while
            // editing that snapshot restores the person's acceleration pick.
            // `seal_draft_task` overrides this with a confirmed available key
            // before a snapshot is ever frozen.
            self.confirmed_backend_key_for(template.video)
                .or(self.selected_backend)
                .or_else(|| backend_by_key(first_backend_for(template.video).key).map(|b| b.key))
                .unwrap_or_else(|| first_backend_for(template.video).key)
                .to_string()
        };
        TaskParams {
            template,
            backend_key,
            quality: self.quality,
            target_size_mib: self.target_size_mb.map(|m| m as u64),
            merge_sequence: self.draft_merge,
            prores_profile: self.prores_profile,
            resolution: self.resolution,
            file_name_mode: self.effective_file_name_mode(),
            custom_name,
            output_dir: clean_path(&settings::resolve_output_dir(&self.output_text)),
            output_content: self.output_content,
            audio_format: self.audio_format,
            remux_only: self.remux_only,
            loudness: self.loudness && !self.remux_only,
            copy_video_stream: self.copy_video_stream,
        }
        .normalized()
    }

    /// Alias used during startup/animations.
    fn current_params(&self) -> TaskParams {
        self.now_params()
    }

    fn apply_params(&mut self, params: &TaskParams) {
        self.template = params.template;
        self.quality = params.quality;
        self.target_size_mb = params.targets_size().map(|m| m.min(u32::MAX as u64) as u32);
        self.target_size_text = self.target_size_mb.map(|m| m.to_string()).unwrap_or_default();
        self.draft_merge = params.merge_sequence;
        self.prores_profile = params.prores_profile;
        self.resolution = params.resolution;
        self.file_name_mode = params.file_name_mode;
        self.custom_name = params.custom_name.clone();
        self.custom_name_dirty = params.file_name_mode == FileNameMode::Custom;
        self.output_text = params.output_dir.clone();
        self.output_content = params.output_content;
        self.audio_format = params.audio_format;
        self.remux_only = params.remux_only;
        self.loudness = params.loudness;
        self.copy_video_stream = params.copy_video_stream;
        self.selected_backend = backend_by_key(&params.backend_key)
            .filter(|b| b.video == params.template.video)
            .map(|b| b.key);
        self.template_menu_open = false;
        self.preview_dirty = true;
    }

    fn editing_task(&self) -> Option<&Task> {
        let ed = self.editing.as_ref()?;
        self.tasks.get(ed.task_id)
    }

    fn editing_task_number(&self) -> Option<usize> {
        let ed = self.editing.as_ref()?;
        self.tasks.index_of(ed.task_id).map(|i| i + 1)
    }

    fn current_inputs(&self) -> Vec<TaskInput> {
        self.queue
            .iter()
            .map(|f| TaskInput {
                id: f.id,
                path: f.path.clone(),
                extras: self.extras.get(&f.id).cloned().unwrap_or_default(),
            })
            .collect()
    }

    fn edit_is_dirty(&self) -> bool {
        let Some(ed) = &self.editing else { return false };
        let params = self.now_params();
        let inputs = self.current_inputs();
        let orig = &ed.original;
        params != orig.params
            || inputs.len() != orig.inputs.len()
            || inputs.iter().zip(orig.inputs.iter()).any(|(a, b)| a.id != b.id || a.path != b.path || a.extras != b.extras)
    }

    fn snapshot_for_stash(&self) -> DraftStash {
        DraftStash {
            target_size_mb: self.target_size_mb,
            target_size_text: self.target_size_text.clone(),
            draft_merge: self.draft_merge,
            queue: self.queue.clone(),
            extras: self.extras.clone(),
            selected: self.selected.clone(),
            focus_idx: self.focus_idx,
            anchor_idx: self.anchor_idx,
            template: self.template,
            prores_profile: self.prores_profile,
            quality: self.quality,
            resolution: self.resolution,
            file_name_mode: self.file_name_mode,
            custom_name: self.custom_name.clone(),
            custom_name_dirty: self.custom_name_dirty,
            output_text: self.output_text.clone(),
            output_content: self.output_content,
            audio_format: self.audio_format,
            remux_only: self.remux_only,
            loudness: self.loudness,
            copy_video_stream: self.copy_video_stream,
            selected_backend: self.selected_backend,
            preview_dirty: self.preview_dirty,
        }
    }

    fn restore_stash(&mut self, stash: DraftStash) {
        self.queue = stash.queue;
        self.extras = stash.extras;
        self.selected = stash.selected;
        self.focus_idx = stash.focus_idx;
        self.anchor_idx = stash.anchor_idx;
        self.template = stash.template;
        self.prores_profile = stash.prores_profile;
        self.quality = stash.quality;
        self.target_size_mb = stash.target_size_mb;
        self.target_size_text = stash.target_size_text;
        self.draft_merge = stash.draft_merge;
        self.resolution = stash.resolution;
        self.file_name_mode = stash.file_name_mode;
        self.custom_name = stash.custom_name;
        self.custom_name_dirty = stash.custom_name_dirty;
        self.output_text = stash.output_text;
        self.output_content = stash.output_content;
        self.audio_format = stash.audio_format;
        self.remux_only = stash.remux_only;
        self.loudness = stash.loudness;
        self.copy_video_stream = stash.copy_video_stream;
        self.selected_backend = stash.selected_backend;
        self.preview_dirty = true;
    }

    /// A task is named after its first input. Multi-file tasks also carry a
    /// localized count of the *additional* inputs (total minus the first), so
    /// the card can keep that count intact while only eliding the filename.
    fn task_display_parts(task: &Task, lang: Lang) -> (String, Option<String>) {
        let base = |path: &str| {
            Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string())
        };
        match task.inputs.as_slice() {
            [] => (String::new(), None),
            [only] => (base(&only.path), None),
            [first, rest @ ..] => (
                base(&first.path),
                Some(tf(lang, "task_more_files", &[("n", &rest.len().to_string())])),
            ),
        }
    }

    /// One-line name used in logs. On screen the two parts are drawn separately
    /// so a long first filename can never cut off the additional-file count.
    fn task_display_name(task: &Task, lang: Lang) -> String {
        let (first, more) = Self::task_display_parts(task, lang);
        match more {
            Some(more) => format!("{first} {more}"),
            None => first,
        }
    }

    fn select_task_kind(&mut self, kind: TaskKind) {
        self.pending_seal_after_probe = None;
        // Choosing an ordinary kind leaves ordered-merge draft mode. Merge
        // itself does not open a wizard: it turns this same draft into an
        // ordered list, leaving files, trim and every compatible sidebar
        // parameter editable until Add to Queue seals the snapshot.
        if kind != TaskKind::Merge {
            self.draft_merge = false;
        } else {
            self.draft_merge = true;
            self.remux_only = false;
            self.output_content = OutputContent::FullVideo;
            self.loudness = false;
            // Remember the Separate fast-copy preference for a later kind;
            // now_params() normalizes copies_video_stream to false for merge.
            self.template_menu_open = false;
            self.task_menu_open = false;
            self.notice = None;
            self.preview_dirty = true;
            let label = tr(self.lang, kind.label_key());
            self.log(tf(self.lang, "log_template_switched", &[("target", label)]), LogTone::Accent);
            return;
        }
        match kind {
            TaskKind::Convert => {
                self.remux_only = false;
                self.output_content = OutputContent::FullVideo;
            }
            TaskKind::Remux => {
                if self.has_draft_trim() {
                    self.set_notice(NoticeKind::Warn, self.t("remux_blocked_title").into(), self.t("remux_blocked_body").into());
                    return;
                }
                if self.has_draft_burn() {
                    self.set_notice(NoticeKind::Warn, self.t("remux_blocked_title").into(), self.t("remux_blocked_burn_body").into());
                    return;
                }
                self.remux_only = true;
                self.output_content = OutputContent::FullVideo;
                self.loudness = false;
                if self.clear_target_size_mode() {
                    self.log_normal(tr(self.lang, "log_target_size_cleared"));
                }
            }
            TaskKind::AudioOnly => {
                if self.has_draft_burn() {
                    self.set_notice(NoticeKind::Warn, self.t("subs_burn_blocked_title").into(), self.t("audio_only_blocked_burn_body").into());
                    return;
                }
                self.remux_only = false;
                self.output_content = OutputContent::AudioOnly;
                if self.clear_target_size_mode() {
                    self.log_normal(tr(self.lang, "log_target_size_cleared"));
                }
            }
            TaskKind::VideoOnly => {
                self.remux_only = false;
                self.output_content = OutputContent::VideoOnly;
                self.loudness = false;
            }
            TaskKind::Separate => {
                self.remux_only = false;
                self.output_content = OutputContent::Separate;
                if self.clear_target_size_mode() {
                    self.log_normal(tr(self.lang, "log_target_size_cleared"));
                }
                // Stream copy cannot make a frame-exact cut or paint hard
                // subtitles. A draft that already carries either enters
                // Separate on the encoding path instead of carrying an
                // impossible default into a task.
                if self.copy_video_stream && (self.has_draft_trim() || self.has_draft_burn()) {
                    let body = if self.has_draft_trim() { self.t("copy_video_auto_off_trim") } else { self.t("copy_video_auto_off_burn") };
                    self.copy_video_stream = false;
                    self.set_notice(NoticeKind::Warn, self.t("copy_video_blocked_title").into(), body.into());
                }
            }
            TaskKind::Merge => unreachable!("merge draft mode returned above"),
        }
        self.preview_dirty = true;
        let label = tr(self.lang, kind.label_key());
        let line = tf(self.lang, "log_template_switched", &[("target", label)]);
        self.log(line, LogTone::Accent);
        if self.backend().is_some() && self.now_params().uses_video_encoder() {
            self.log_encoder_info();
        }
    }

    fn enqueue_draft_task(&mut self) {
        let _ = self.seal_draft_task(false);
    }

    /// Freeze the current draft into one immutable task snapshot. Both the
    /// "Add to Queue" button and the one-click Start path go through here so
    /// preflight checks, notices and cleanup are always identical.
    /// `auto_start` records the intent if the backend probe has not yet
    /// produced a confirmed usable encoder. Returns the new task id, or
    /// `None` when the draft stayed untouched.
    fn seal_draft_task(&mut self, auto_start: bool) -> Option<u64> {
        if self.trim_dialog.is_some() || self.subtitle_dialog.is_some() {
            self.set_notice(NoticeKind::Info, self.t("finish_dialog_title").into(), self.t("finish_dialog_body").into());
            return None;
        }
        if self.reject_invalid_target_size() {
            return None;
        }
        if self.queue.is_empty() {
            self.set_notice(NoticeKind::Warn, self.t("mb_no_files_title").into(), self.t("task_enqueue_empty_hint").into());
            return None;
        }
        // An ordered merge uses this same normal draft action, but refuses to
        // seal an incomplete/incompatible draft with a specific explanation
        // instead of letting it fail later when the queued task starts.
        if let Some(problem) = self.merge_draft_problem() {
            let body = if problem == "merge_soft_subs_short" { self.t("merge_soft_subs_block").to_string() } else { self.t(problem).to_string() };
            self.set_notice(NoticeKind::Warn, self.t("merge_blocked_title").into(), body);
            return None;
        }
        // A valid encoder must exist for the snapshot if this task needs one;
        // keep the same defensive behaviour as the old Start button.
        let mut params = self.now_params();
        let inputs = self.current_inputs();
        if let Err(err) = crate::task_exec::validate_task_inputs(&params, &inputs) {
            let detail = crate::task_exec::prepare_error_detail(self.lang, &err);
            self.set_notice(NoticeKind::Warn, self.t("task_preflight_title").into(), detail);
            return None;
        }
        if params.uses_video_encoder() {
            // Freeze only a backend that really passed a background trial
            // encode. Never fall back to an untested hardware encoder just
            // because the user clicked Start before the probe finished.
            if let Some(key) = self.confirmed_backend_key_for(self.template.video) {
                params.backend_key = key.to_string();
            } else {
                self.request_codec_probe(self.template.video);
                self.set_notice(NoticeKind::Info, self.t("encoder_waiting_title").into(), self.t("encoder_waiting_body").into());
                self.pending_seal_after_probe = Some((auto_start, self.template.video));
                return None;
            }
        }
        let Some(id) = self.tasks.enqueue(params, inputs) else {
            self.set_notice(NoticeKind::Warn, self.t("mb_no_files_title").into(), self.t("task_enqueue_empty_hint").into());
            return None;
        };
        let now = Instant::now();
        self.tasks_collapsed = false;
        self.task_error_open = None;
        self.task_enter = Some((id, now));
        self.task_flash = Some((id, now));
        self.scroll_task_to = Some(id);
        let file_count = self.queue.len();
        let lang = self.lang;
        let name = self.tasks.get(id).map(|task| Self::task_display_name(task, lang)).unwrap_or_default();
        self.queue.clear();
        self.extras.clear();
        self.selected.clear();
        self.focus_idx = None;
        self.anchor_idx = None;
        self.preview_dirty = false;
        self.notice = None;
        // A merge is per-draft, like the files it consumed. The next fresh
        // draft starts as an ordinary conversion until Merge is chosen again.
        self.draft_merge = false;
        self.drag_draft = None;
        self.drag_draft_insert = None;
        // Naming is per-draft too: every new task starts from Original again,
        // never inheriting Random or the previous custom text.
        self.reset_draft_naming();
        let line = tf(self.lang, "log_task_enqueued", &[("name", &name), ("n", &file_count.to_string())]);
        self.log(line, LogTone::Accent);
        let status = tf(self.lang, "status_task_enqueued", &[("n", &self.tasks.len().to_string())]);
        self.set_status(status);
        Some(id)
    }

    /// Double-clicking a task card opens the output folder frozen into that
    /// task's snapshot. It never enters or disturbs snapshot editing, and it
    /// works for queued/running/paused/finished cards without touching the
    /// draft. A folder that does not exist yet is explained rather than
    /// creating directories as a side effect of a click.
    fn open_task_output_folder(&mut self, id: u64) {
        let Some(task) = self.tasks.get(id) else { return };
        let dir = clean_path(&settings::resolve_output_dir(&task.params.output_dir));
        if !Path::new(&dir).is_dir() {
            let title = self.t("task_output_missing_title").to_string();
            let body = tf(self.lang, "task_output_missing_body", &[("path", &dir)]);
            self.set_notice(NoticeKind::Info, title, body);
            return;
        }
        // A finished task opens its folder with the first published result
        // selected. `task_results` keeps input order, so "first" means the
        // first successful deliverable, skipping failed rows without a file.
        // Incomplete tasks (queued/running/interrupted before any completion)
        // still just open their frozen destination folder.
        if task.state.is_completed() {
            let first_published = self.task_results.get(&id).and_then(|files| {
                files.iter().find_map(|file| match &file.status {
                    RowStatus::Done { final_path } if !final_path.is_empty() && Path::new(final_path).is_file() => Some(final_path.clone()),
                    _ => None,
                })
            });
            if let Some(path) = first_published {
                (self.reveal_result)(&path);
                return;
            }
        }
        (self.open_folder)(&dir);
    }

    fn enter_task_edit(&mut self, id: u64) {
        if self.is_busy() {
            self.set_notice(NoticeKind::Info, self.t("task_locked_tip").into(), String::new());
            return;
        }
        if self.trim_dialog.is_some() || self.subtitle_dialog.is_some() {
            return;
        }
        if let Some(ed) = &self.editing {
            if ed.task_id == id {
                return;
            }
            if self.edit_is_dirty() {
                // Unsaved edits belong to the active snapshot. Keep the working
                // copy intact; Update or Cancel in the sidebar decides its fate.
                return;
            }
            // Nothing was changed: the current snapshot is only being
            // inspected, so put the untouched draft back and follow the user's
            // explicit edit request to the next snapshot without a
            // cancel/discard step.
            self.restore_after_edit();
        }
        let Some(task) = self.tasks.get(id).cloned() else { return };
        let stash = self.snapshot_for_stash();
        self.queue = task
            .inputs
            .iter()
            .map(|i| {
                let mut item = FileItem::from_path(i.id, i.path.clone());
                item.status = RowStatus::Pending;
                item
            })
            .collect();
        self.extras = task.inputs.iter().map(|i| (i.id, i.extras.clone())).collect();
        self.selected.clear();
        self.focus_idx = None;
        self.anchor_idx = None;
        self.apply_params(&task.params);
        if !self.codec_probe_done(task.params.template.video) {
            self.request_codec_probe(task.params.template.video);
        }
        self.editing = Some(EditSession { task_id: id, original: task, stash });
        self.task_error_open = None;
        self.notice = None;
        self.template_menu_open = false;
        let n = self
            .tasks
            .index_of(id)
            .map(|i| i + 1)
            .map(|i| format!("{i:02}"))
            .unwrap_or_else(|| id.to_string());
        let line = tf(self.lang, "log_task_edit_started", &[("n", &n)]);
        self.log(line, LogTone::Accent);
    }

    fn restore_after_edit(&mut self) {
        if let Some(ed) = self.editing.take() {
            self.restore_stash(ed.stash);
        }
    }

    fn cancel_task_edit(&mut self) {
        if self.editing.is_none() {
            return;
        }
        if self.edit_is_dirty() {
            self.discard_edit_dialog = true;
            return;
        }
        self.finish_cancel_task_edit();
    }

    fn finish_cancel_task_edit(&mut self) {
        if self.editing.is_none() {
            return;
        }
        self.restore_after_edit();
        self.discard_edit_dialog = false;
        self.confirm_rerun_dialog = false;
        self.clear_tasks_dialog = false;
        self.pending_seal_after_probe = None;
        self.task_error_open = None;
        self.template_menu_open = false;
        self.notice = None;
        self.set_status(self.t("status_edit_cancelled").into());
    }

    fn update_task_snapshot(&mut self) {
        let Some(ed) = &self.editing else { return };
        // Merely viewing a task snapshot with no changes must never reset a
        // completed or interrupted task. Finished tasks require an explicit
        // rerun confirmation; unfinished ones simply exit the view.
        if !self.edit_is_dirty() {
            let completed = self.tasks.get(ed.task_id).map(|t| t.state.is_completed()).unwrap_or(false);
            if completed {
                self.confirm_rerun_dialog = true;
            } else {
                self.finish_cancel_task_edit();
            }
            return;
        }
        self.commit_task_snapshot_update();
    }

    fn commit_task_snapshot_update(&mut self) {
        let Some(ed) = &self.editing else { return };
        let id = ed.task_id;
        if self.reject_invalid_target_size() {
            return;
        }
        if self.queue.is_empty() {
            self.set_notice(NoticeKind::Warn, self.t("mb_no_files_title").into(), self.t("task_enqueue_empty_hint").into());
            return;
        }
        let was_partial = self.tasks.get(id).map(|t| t.state.is_interrupted()).unwrap_or(false);
        let params = self.now_params();
        let inputs = self.current_inputs();
        if let Err(err) = crate::task_exec::validate_task_inputs(&params, &inputs) {
            let detail = crate::task_exec::prepare_error_detail(self.lang, &err);
            self.set_notice(NoticeKind::Warn, self.t("task_preflight_title").into(), detail);
            return;
        }
        if !self.tasks.update_snapshot(id, params, inputs) {
            return;
        }
        // A half-finished or completed attempt belongs to the old snapshot;
        // the edited task starts again from its first input.
        self.task_results.remove(&id);
        self.task_flash = Some((id, Instant::now()));
        let lang = self.lang;
        let name = self.tasks.get(id).map(|task| Self::task_display_name(task, lang)).unwrap_or_default();
        let n = self.tasks.index_of(id).map(|i| i + 1).unwrap_or(0);
        let label = format!("{n:02}");
        self.restore_after_edit();
        self.discard_edit_dialog = false;
        self.confirm_rerun_dialog = false;
        self.clear_tasks_dialog = false;
        self.task_error_open = None;
        self.template_menu_open = false;
        self.notice = None;
        self.preview_dirty = true;
        let line = tf(self.lang, "log_task_snapshot_updated", &[("n", &label), ("name", &name)]);
        self.log(line, LogTone::Accent);
        if was_partial {
            self.log(self.t("edit_restart_warning").to_string(), LogTone::Dim);
        }
        let status = tf(self.lang, "status_task_updated", &[("n", &label)]);
        self.set_status(status);
    }

    fn clear_all_tasks_now(&mut self) {
        self.pending_seal_after_probe = None;
        self.tasks.clear();
        self.task_results.clear();
        self.task_error_open = None;
        self.task_files_open = None;
        self.selected_failed_input = None;
        self.clear_tasks_dialog = false;
        if self.editing.is_some() {
            self.finish_cancel_task_edit();
        }
    }

    /// Re-run only a task's failed inputs as a brand-new sealed task. The
    /// original card and its outcomes stay untouched; the new task passes
    /// through the normal never-overwrite naming and QC pipeline.
    fn rerun_failed_as_new_task(&mut self, id: u64) {
        if self.is_busy() || self.editing.is_some() {
            return;
        }
        let Some(task) = self.tasks.get(id).cloned() else { return };
        let failed = self.task_failed_files(id, false);
        let failed_inputs = if task.params.merge_sequence {
            // A merge is one atomic deliverable: rerun all ordered segments.
            task.inputs.clone()
        } else {
            let failed_ids: HashSet<ItemId> = failed.iter().map(|f| f.id).collect();
            task.inputs.iter().filter(|i| failed_ids.contains(&i.id)).cloned().collect()
        };
        if failed_inputs.is_empty() {
            return;
        }
        let n = failed_inputs.len();
        if let Some(new_id) = self.tasks.enqueue(task.params.clone(), failed_inputs) {
            self.tasks_collapsed = false;
            let now = Instant::now();
            self.task_enter = Some((new_id, now));
            self.task_flash = Some((new_id, now));
            self.scroll_task_to = Some(new_id);
            self.set_status(tf(self.lang, "status_rerun_failed_queued", &[("n", &n.to_string())]));
        }
    }

    /// One-click removal of unburned soft subtitle attachments from a merge
    /// draft. Burned subtitles are allowed in a merge and are kept.
    fn clear_draft_soft_subtitles(&mut self) {
        let ids: Vec<ItemId> = self.queue.iter().map(|f| f.id).collect();
        let mut cleared = 0usize;
        for id in ids {
            if let Some(entry) = self.extras.get_mut(&id) {
                if !entry.burn_in && !entry.subtitles.is_empty() {
                    entry.subtitles.clear();
                    cleared += 1;
                }
            }
        }
        self.preview_dirty = true;
        self.notice = None;
        self.set_status(tf(self.lang, "status_clear_soft_subs", &[("n", &cleared.to_string())]));
    }

    fn task_failure_defaults(&self, task: &Task, raw: String, reason: FailureReason) -> Vec<FileItem> {
        task.inputs
            .iter()
            .map(|input| {
                let mut item = FileItem::from_path(input.id, input.path.clone());
                item.status = RowStatus::Failed { detail: raw.clone(), reason: Some(reason) };
                item
            })
            .collect()
    }

    fn dispatch_next_task(&mut self, ctx: &egui::Context) -> bool {
        if self.lifecycle != Lifecycle::Running || self.batch.is_some() {
            return false;
        }
        loop {
            let Some(task_id) = self.tasks.next_runnable().map(|t| t.id) else {
                return false;
            };
            let Some(task) = self.tasks.get(task_id).cloned() else { return false };
            let pending: Vec<TaskInput> = self.tasks.pending_inputs(task_id).into_iter().cloned().collect();
            if pending.is_empty() {
                // Everything was already finished before a Stop landed (or a
                // stored result covers every input): settle the task in place
                // instead of picking it again on the next dispatch.
                let stored = self.task_results.remove(&task_id).unwrap_or_default();
                let results: Vec<FileItem> = task
                    .inputs
                    .iter()
                    .map(|i| {
                        if let Some(done) = stored.iter().find(|f| f.id == i.id) {
                            return done.clone();
                        }
                        let mut f = FileItem::from_path(i.id, i.path.clone());
                        f.status = RowStatus::Done { final_path: String::new() };
                        f
                    })
                    .collect();
                let done = results.iter().filter(|f| matches!(f.status, RowStatus::Done { .. })).count();
                let failed = results.iter().filter(|f| matches!(f.status, RowStatus::Failed { .. })).count();
                self.task_results.insert(task_id, results);
                self.tasks.mark_completed(task_id, done, failed);
                continue;
            }
            let run_task = Task {
                id: task.id,
                params: task.params.clone(),
                inputs: pending.clone(),
                checked: task.checked,
                state: TaskState::Queued,
            };
            let batch_id = self.next_batch_id;
            self.next_batch_id += 1;
            match prepare_batch(
                batch_id,
                &self.ffmpeg_cmd,
                &run_task,
                self.concurrency.clamp(1, 16) as usize,
                self.verify_output_integrity,
            ) {
                Ok(prepared) => {
                    let total = prepared.total();
                    let item_ids = prepared.item_ids.clone();
                    let job = prepared.job;
                    let backend_static = backend_by_key(&job.backend_key)
                        .map(|b| b.key)
                        .unwrap_or_else(|| first_backend_for(job.template.video).key);
                    let template = job.template;
                    let quality = job.quality;
                    let target_size_mib = job.target_size_mib;
                    let prores_profile = job.prores_profile;
                    let resolution = job.resolution;
                    let file_name_mode = job.file_name_mode;
                    let output_content = job.output_content;
                    let audio_format = job.audio_format;
                    let remux_only = job.remux_only;
                    let copy_video_stream = job.copy_video_stream;
                    let finals = job.finals.clone();
                    self.log_task_start(&task, &job, total);
                    let (control, rx) = worker::spawn_batch(job);
                    self.worker_rx = Some(rx);
                    self.tasks.set_state(task_id, TaskState::Running);
                    self.active_items = if task.params.merge_sequence {
                        // A merge has one outcome (the joined film) even
                        // though its snapshot holds several ordered segments.
                        pending
                            .first()
                            .map(|i| {
                                let mut item = FileItem::from_path(item_ids[0], i.path.clone());
                                item.planned = finals.first().cloned();
                                item.status = RowStatus::Pending;
                                item
                            })
                            .into_iter()
                            .collect()
                    } else {
                        pending
                            .iter()
                            .enumerate()
                            .map(|(idx, i)| {
                                let mut item = FileItem::from_path(i.id, i.path.clone());
                                item.planned = finals.get(idx).cloned();
                                item.status = RowStatus::Pending;
                                item
                            })
                            .collect()
                    };
                    self.batch = Some(BatchRun {
                        id: batch_id,
                        task_id,
                        control: Some(control),
                        active_elapsed: 0.0,
                        active_since: Some(Instant::now()),
                        phase: BatchPhase::Running,
                        backend_key: backend_static,
                        template,
                        quality,
                        target_size_mib,
                        prores_profile,
                        resolution,
                        file_name_mode,
                        output_content,
                        audio_format,
                        remux_only,
                        copy_video_stream,
                        item_ids,
                        total,
                        finished: 0,
                        succeeded: 0,
                        failed: 0,
                        fractions: vec![0.0; total],
                        displayed: vec![0.0; total],
                        stopping: false,
                    });
                    self.scroll_to_idx = Some(0);
                    ctx.request_repaint();
                    return true;
                }
                Err(err) => {
                    let reason = crate::task_exec::prepare_error_reason(&err);
                    let raw = crate::task_exec::prepare_error_detail(self.lang, &err);
                    let line = tf(self.lang, "log_task_preflight_failed", &[("name", &Self::task_display_name(&task, self.lang)), ("err", &raw)]);
                    self.log(line, LogTone::Bad);
                    // Only the inputs still pending in this attempt fail; files
                    // already published by an earlier portion keep their results.
                    let files = self.task_failure_defaults(&run_task, raw, reason);
                    if let Some(info) = &mut self.run_info {
                        info.failed_files += files.len();
                        info.finished_tasks += 1;
                    }
                    self.store_task_results(task_id, files);
                    self.task_alerts.insert(task_id, Instant::now());
                    let (done, failed) = self
                        .task_results
                        .get(&task_id)
                        .map(|stored| {
                            let done = stored.iter().filter(|f| matches!(f.status, RowStatus::Done { .. })).count();
                            let failed = stored.iter().filter(|f| matches!(f.status, RowStatus::Failed { .. })).count();
                            (done, failed)
                        })
                        .unwrap_or((0, 0));
                    self.tasks.mark_completed(task_id, done, failed);
                    continue;
                }
            }
        }
    }

    fn log_task_start(&mut self, task: &Task, job: &BatchJob, total: usize) {
        let lang = self.lang;
        let params = &task.params;
        let remux_only = job.remux_only;
        let output_content = job.output_content;
        let audio_format = job.audio_format;
        let template = job.template;
        let concurrency = job.concurrency;
        let audio_only_now = output_content == OutputContent::AudioOnly;
        if job.copy_video_stream {
            // No picture encoder was selected or launched. Say exactly what
            // the fast path does instead of borrowing an encoder name, grade
            // or target codec that never reached FFmpeg.
            let line = tf(
                lang,
                "log_start_copy_video",
                &[
                    ("total", &total.to_string()),
                    ("n", &concurrency.to_string()),
                    ("container", template.container.display()),
                    ("audio", audio_format.display()),
                ],
            );
            self.log(line, LogTone::Accent);
            self.log_output_plan(&job.sources, &job.finals, &job.output_dir);
            return;
        }
        if job.merge {
            let backend_label = backend_by_key(job.backend_key.as_str()).map(|b| b.label.to_string()).unwrap_or_else(|| "?".into());
            let quality = job
                .target_size_mib
                .map(|m| tf(lang, "task_sum_target", &[("size", &m.to_string())]))
                .unwrap_or_else(|| tr(lang, params.quality.label_key()).to_string());
            let line = tf(
                lang,
                "log_start_merge",
                &[
                    ("n", &job.sources.len().to_string()),
                    ("label", &backend_label),
                    ("target", &template.label()),
                    ("quality", &quality),
                    ("resolution", tr(lang, job.resolution.label_key())),
                ],
            );
            self.log(line, LogTone::Accent);
            if let Some(first_final) = job.finals.first() {
                let line = tf(lang, "log_output_planned", &[("src", &job.sources[0]), ("dst", first_final)]);
                self.log(line, LogTone::Normal);
            }
            return;
        }
        let grade = if remux_only {
            tr(lang, "remux_log_detail").to_string()
        } else if audio_only_now {
            // No tier reaches the audio-only encoder; record the actual policy.
            tr(lang, "audio_quality_source").to_string()
        } else if template.video == VideoCodec::ProRes {
            job.prores_profile.display().to_string()
        } else if let Some(size) = job.target_size_mib {
            tf(lang, "task_sum_target", &[("size", &size.to_string())])
        } else {
            tr(lang, params.quality.label_key()).to_string()
        };
        let rlabel = if remux_only || audio_only_now {
            "—".to_string()
        } else {
            tr(lang, job.resolution.label_key()).to_string()
        };
        let label_now = if remux_only {
            tr(lang, "remux_log_label").to_string()
        } else if audio_only_now {
            tr(lang, "audio_log_label").to_string()
        } else {
            backend_by_key(job.backend_key.as_str()).map(|b| b.label.to_string()).unwrap_or_else(|| "?".into())
        };
        let audio_target = format!("{} {}", audio_format.display(), tr(lang, "content_audio_only"));
        let target = if audio_only_now { audio_target } else { template.label().to_string() };
        let start_line = tf(
            lang,
            "log_start",
            &[
                ("total", &total.to_string()),
                ("n", &concurrency.to_string()),
                ("label", &label_now),
                ("target", &target),
                ("quality", &grade),
                ("resolution", &rlabel),
            ],
        );
        self.log(start_line, LogTone::Accent);
        self.log_output_plan(&job.sources, &job.finals, &job.output_dir);
        if !remux_only && !audio_only_now && !job.copy_video_stream && backend_by_key(job.backend_key.as_str()).map(|b| b.codec) == Some("libsvtav1") {
            let line = tf(lang, "log_cpu_slow", &[]);
            self.log(line, LogTone::Dim);
        }
    }

    /// Settle the task that was running. It always stays in its queue slot:
    /// a stop keeps it as Interrupted with the unfinished inputs pending, and
    /// a natural finish marks it Completed in place. Per-file outcomes are
    /// accumulated here so a resumed task keeps the files it already
    /// published or failed before the stop.
    fn archive_active_task(&mut self, task_id: u64, stopped: bool) {
        if self.tasks.get(task_id).is_none() {
            self.active_items.clear();
            return;
        }
        let items = std::mem::take(&mut self.active_items);
        if stopped {
            let (finished, _unfinished): (Vec<FileItem>, Vec<FileItem>) = items
                .into_iter()
                .partition(|f| matches!(f.status, RowStatus::Done { .. } | RowStatus::Failed { .. }));
            let ids: Vec<u64> = finished.iter().map(|f| f.id).collect();
            self.tasks.mark_interrupted(task_id, ids);
            if !finished.is_empty() {
                self.store_task_results(task_id, finished);
            }
        } else {
            let current: Vec<FileItem> = items
                .into_iter()
                .map(|mut f| {
                    if matches!(f.status, RowStatus::Pending | RowStatus::Running { .. }) {
                        f.status = RowStatus::Failed {
                            detail: tr(self.lang, "fail_raw_missing_result").to_string(),
                            reason: Some(FailureReason::Unknown),
                        };
                    }
                    f
                })
                .collect();
            self.store_task_results(task_id, current);
            let (done, failed) = self
                .task_results
                .get(&task_id)
                .map(|files| {
                    let done = files.iter().filter(|f| matches!(f.status, RowStatus::Done { .. })).count();
                    let failed = files.iter().filter(|f| matches!(f.status, RowStatus::Failed { .. })).count();
                    (done, failed)
                })
                .unwrap_or((0, 0));
            self.tasks.mark_completed(task_id, done, failed);
            // One user-facing success notice per task, never per file and
            // never for a stopped, failed or partially failed task. The
            // preference is checked at completion time so turning it off in
            // Settings immediately silences later tasks. The sink is
            // injectable for deterministic tests; production plays the
            // bundled completion chime and shows a native desktop notice.
            if done > 0 && failed == 0 && !stopped && self.notify_on_success {
                let title = self.t("notify_success_title").to_string();
                let body = tf(self.lang, "notify_success_body", &[("done", &done.to_string())]);
                let notify = self.notify_success;
                let _ = notify(&title, &body, self.notify_volume);
            }
        }
    }

    /// Add finished file outcomes to a task's stored results, keeping the
    /// task's own input order so summaries and the first reported failure are
    /// stable when a resumed task has finished files from both portions.
    fn store_task_results(&mut self, task_id: u64, files: Vec<FileItem>) {
        if files.is_empty() {
            return;
        }
        let entry = self.task_results.entry(task_id).or_default();
        for file in files {
            if let Some(existing) = entry.iter_mut().find(|f| f.id == file.id) {
                *existing = file;
            } else {
                entry.push(file);
            }
        }
        if let Some(task) = self.tasks.get(task_id) {
            let order: HashMap<ItemId, usize> = task.inputs.iter().enumerate().map(|(i, input)| (input.id, i)).collect();
            entry.sort_by_key(|f| order.get(&f.id).copied().unwrap_or(usize::MAX));
        }
    }

    fn finish_run(&mut self, ctx: &egui::Context, stopped: bool) {
        self.lifecycle = Lifecycle::Stopped;
        let info = self.run_info.take();
        let (done, failed, elapsed) = info
            .map(|i| {
                let elapsed = i.elapsed
                    + i.active_since.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
                (i.done_files, i.failed_files, elapsed)
            })
            .unwrap_or((0, 0, 0.0));
        let total = done + failed;
        self.completion = Some(Completion { stopped, done, failed, total, elapsed });
        self.set_status(self.t(if stopped { "stopped_by_user" } else { "done" }).into());
        self.batch = None;
        self.worker_rx = None;
        self.active_items.clear();
        self.flush_pending_preferences();
        ctx.request_repaint();
        if self.exit_after_stop {
            self.exit_after_stop = false;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    /// Sources that still belong to unfinished work: pending rows, running
    /// rows and paused rows all stay in `queue`. Completed history is kept in
    /// `completed` and deliberately never locks filename settings.
    fn unfinished_sources(&self) -> Vec<String> {
        self.queue.iter().map(|f| f.path.clone()).collect()
    }

    fn original_file_name_blocked(&self) -> bool {
        let dir = clean_path(&settings::resolve_output_dir(&self.output_text));
        naming::original_name_blocked(&dir, &self.unfinished_sources())
    }

    /// What the sidebar and planner show right now. Normally this is simply
    /// the stored choice; choosing Original while the output folder is also
    /// an unfinished task's source folder is presented as forced RandomSuffix.
    /// This is a pure derivation: the user's saved choice is never mutated,
    /// so clearing the conflict restores Original automatically.
    fn effective_file_name_mode(&self) -> FileNameMode {
        let requested = self.file_name_mode;
        if requested == FileNameMode::Original && self.original_file_name_blocked() {
            FileNameMode::RandomSuffix
        } else {
            requested
        }
    }

    /// Selected backend, only when it belongs to the current template's codec.
    fn backend(&self) -> Option<&'static Backend> {
        self.selected_backend
            .and_then(backend_by_key)
            .filter(|b| b.video == self.template.video)
    }

    /// Backend really confirmed by a background trial encode for `video`.
    /// A user's manual choice wins only when it passed the probe; otherwise
    /// the first available backend in preference order is used. Never falls
    /// back to an untested hardware encoder.
    fn confirmed_backend_key_for(&self, video: VideoCodec) -> Option<&'static str> {
        let selected = self.selected_backend.filter(|key| {
            backend_by_key(key).map(|b| b.video) == Some(video)
                && self.probe_state(key) == ProbeState::Available
        });
        selected.or_else(|| preferred_backend_in(&self.availability, video))
    }

    fn codec_probe_done(&self, video: VideoCodec) -> bool {
        self.probe_done.contains(&video)
    }

    fn codec_probe_running(&self, video: VideoCodec) -> bool {
        self.probe_started.contains(&video) && !self.probe_done.contains(&video)
    }

    fn current_codec_probing(&self) -> bool {
        self.codec_probe_running(self.template.video)
    }

    fn probe_state(&self, key: &str) -> ProbeState {
        probe_state_in(&self.availability, key)
    }

    // ---------------------------------------------------------------- probing

    fn log_ffmpeg_source(&mut self) {
        let text = match self.ffmpeg_source {
            FfmpegSource::Missing => tf(self.lang, "log_ffmpeg_missing_src", &[]),
            FfmpegSource::Bundled | FfmpegSource::Vendor => tf(self.lang, "log_ffmpeg_bundled", &[]),
            FfmpegSource::Beside => tf(self.lang, "log_ffmpeg_beside", &[("path", &self.ffmpeg_cmd)]),
            FfmpegSource::Path => tf(self.lang, "log_ffmpeg_path", &[("path", &self.ffmpeg_cmd)]),
        };
        self.log(text, LogTone::Dim);
    }

    /// Start a fresh real-trial pass over every codec, `first` ahead of the
    /// rest, on the single background probe worker. Verdicts of the previous
    /// pass are replaced wholesale; events still in flight from it belong to
    /// an older generation and are ignored when they arrive.
    fn start_probe_pass(&mut self, first: VideoCodec, report_version: bool) {
        let order = lock_schedule(&self.probe_schedule).start_pass(first, report_version);
        self.probe_started = order;
        self.probe_done.clear();
        self.manual_reprobes.clear();
        self.ensure_probe_worker();
    }

    /// Make sure one background worker is draining the shared schedule. All
    /// real trial encodes happen on that thread, one FFmpeg child at a time,
    /// so a full launch sweep never piles up hardware encoder sessions or
    /// keeps several probe processes resident at once.
    fn ensure_probe_worker(&mut self) {
        let mut plan = lock_schedule(&self.probe_schedule);
        if plan.worker_active || (plan.urgent.is_empty() && plan.queue.is_empty()) {
            return;
        }
        plan.worker_active = true;
        drop(plan);
        let schedule = Arc::clone(&self.probe_schedule);
        let tx = self.probe_tx.clone();
        let cmd = self.ffmpeg_cmd.clone();
        std::thread::spawn(move || loop {
            let next = {
                let mut plan = lock_schedule(&schedule);
                let next = plan.next_job();
                if next.is_none() {
                    plan.worker_active = false;
                }
                next
            };
            let Some((generation, job)) = next else {
                return;
            };
            let video = job.video;
            if job.report_version {
                let version = ffmpeg::ffmpeg_version(&cmd);
                if tx.send(ProbeEvent::Version { generation, version }).is_err() {
                    return;
                }
            }
            for backend in backends_for(video) {
                let ok = ffmpeg::probe_backend(&cmd, backend);
                if tx.send(ProbeEvent::Backend { generation, key: backend.key, available: ok }).is_err() {
                    return;
                }
                if !lock_schedule(&schedule).is_current(generation) {
                    // A manual re-detect replaced the pass while this backend
                    // was running. Its remaining verdicts belong to the stale
                    // generation; move on to the new plan instead.
                    break;
                }
            }
            if tx.send(ProbeEvent::Done { generation, video }).is_err() {
                return;
            }
        });
    }

    /// The UI wants `video`'s verdicts now. Cached results are reused as they
    /// are; if its pass is still queued behind other codecs it is moved to the
    /// front, so a template switch waits at most for the single codec already
    /// in flight, never for the rest of the sweep.
    fn request_codec_probe(&mut self, video: VideoCodec) {
        let enrolled = self.probe_started.contains(&video);
        {
            let mut plan = lock_schedule(&self.probe_schedule);
            plan.bump(video);
            if !enrolled {
                // Not part of any pass yet (a UI state built without the
                // launch sweep): schedule it on its own.
                plan.urgent.push_back(ProbeJob { video, report_version: false });
            }
        }
        if !enrolled {
            self.probe_started.push(video);
        }
        self.ensure_probe_worker();
    }

    /// First available backend for the current codec in preference order.
    fn preferred_backend(&self, video: VideoCodec) -> Option<&'static str> {
        preferred_backend_in(&self.availability, video)
    }

    /// Manual re-detect from the Acceleration heading. Every cached verdict
    /// goes back to "Checking…" and a fresh real-trial pass runs in the
    /// background on every codec, the current one first, so later template
    /// switches keep using verdicts from this pass instead of reusing or
    /// waiting on stale ones. The running batch, if any, is untouched: it
    /// already latched its encoder. The current codec keeps its selection
    /// while its rows refill and is re-picked only once its pass finishes.
    fn redetect_backends(&mut self, ctx: &egui::Context) {
        let video = self.template.video;
        if self.codec_probe_running(video) {
            return;
        }
        for backend in ALL_BACKENDS {
            if let Some(slot) = self.availability.iter_mut().find(|(k, _)| *k == backend.key) {
                slot.1 = ProbeState::Pending;
            }
        }
        self.start_probe_pass(video, false);
        // Every codec is re-tested by hand for this pass: none of them may
        // let an individual backend result take over the selection early.
        self.manual_reprobes = VideoCodec::ALL.to_vec();
        let line = tf(self.lang, "log_redetect_encoders", &[]);
        self.log(line, LogTone::Accent);
        ctx.request_repaint();
    }

    fn poll_probe(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        while let Ok(ev) = self.probe_rx.try_recv() {
            events.push(ev);
        }
        if events.is_empty() {
            return;
        }
        let lang = self.lang;
        let current = lock_schedule(&self.probe_schedule).generation;
        for ev in events {
            match ev {
                ProbeEvent::Version { generation, version: v } => {
                    if generation != current {
                        continue;
                    }
                    if !v.is_empty() {
                        let line = tf(lang, "log_ffmpeg_version", &[("ver", &v)]);
                        self.log(line, LogTone::Dim);
                    }
                }
                ProbeEvent::Backend { generation, key, available } => {
                    if generation != current {
                        continue;
                    }
                    record_probe_verdict(
                        &mut self.availability,
                        &mut self.selected_backend,
                        self.template.video,
                        &self.manual_reprobes,
                        key,
                        available,
                    );
                }
                ProbeEvent::Done { generation, video } => {
                    if generation != current {
                        continue;
                    }
                    self.manual_reprobes.retain(|v| *v != video);
                    if !self.probe_done.contains(&video) {
                        self.probe_done.push(video);
                    }
                    if self.template.video != video {
                        continue;
                    }
                    // Keep the user's pick if it passed again; otherwise fall
                    // back to the first usable backend of this family.
                    self.selected_backend = settle_probe_selection(&self.availability, self.selected_backend, video);
                    match self.backend() {
                        Some(b) => {
                            let line = tf(lang, "log_acceleration", &[("label", b.label)]);
                            self.log(line, LogTone::Accent);
                        }
                        None => {
                            let line = tf(lang, "log_no_encoder_codec", &[("codec", video.display())]);
                            self.log(line, LogTone::Bad);
                        }
                    }
                    for backend in backends_for(video) {
                        let ok = self.probe_state(backend.key) == ProbeState::Available;
                        let status = tr(lang, if ok { "log_available" } else { "log_unavailable" });
                        self.log_normal(format!("  {:<22} {}", backend.label, status));
                    }
                    if self.backend().is_some() {
                        self.log_encoder_info();
                    }
                }
            }
        }
        self.resume_pending_seal_after_probe(ctx);
        ctx.request_repaint();
    }

    /// Continue a Start press that was deferred until the background probe
    /// produced a confirmed usable encoder. Any template switch or manual
    /// cancellation clears the intent first so nothing auto-starts behind the
    /// user's back.
    fn resume_pending_seal_after_probe(&mut self, ctx: &egui::Context) {
        let Some((auto_start, want_video)) = self.pending_seal_after_probe else { return };
        if want_video != self.template.video {
            self.pending_seal_after_probe = None;
            return;
        }
        if self.confirmed_backend_key_for(want_video).is_some() {
            self.pending_seal_after_probe = None;
            let sealed = self.seal_draft_task(auto_start);
            if auto_start && sealed.is_some() {
                self.begin_batch(ctx);
            }
        } else if self.codec_probe_done(want_video) {
            self.pending_seal_after_probe = None;
            let body = tf(self.lang, "log_no_encoder_codec", &[("codec", &want_video.display().to_string())]);
            self.set_notice(NoticeKind::Error, self.t("encoder_none_found").into(), body);
        }
    }

    /// Recipe whose real output size the grey target suggestion should
    /// estimate. None while a batch owns the machine, while target mode is
    /// active (the entered cap replaces the suggestion), and for modes without
    /// a lossy main-picture encode. The estimate describes the first draft
    /// file; in target mode each file is independently capped at the entered size.
    fn draft_estimate_request(&self) -> Option<EstimateRequest> {
        // A merge cap applies to the single joined output over the sum of all
// kept clip durations; a one-clip trial would materially understate it.
        // Do not show or spend time on a misleading single-file estimate.
        if self.is_busy()
            || self.target_size_mb.is_some()
            || !self.target_size_text.is_empty()
            || self.draft_merge
            || !self.target_size_supported_now()
        {
            return None;
        }
        let first = self.queue.first()?;
        let backend = self.backend()?;
        let meta = std::fs::metadata(&first.path).ok()?;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let window = self.extras.get(&first.id).and_then(|e| e.trim).map(|t| EstimateWindow {
            start_sec: t.start_sec,
            duration_sec: t.duration_sec(),
        });
        let window_key = window.map(|w| format!("{:.6}:{:.6}", w.start_sec, w.duration_sec)).unwrap_or_default();
        // Identity includes the file version so replacing a source on disk
        // invalidates its old measurement, plus every recipe input that changes
        // encoded bytes. Path is debug-quoted; all fields are unambiguous.
        let key = format!(
            "{:?}|{}|{}|{}|{}|{}|{}|{}",
            first.path,
            meta.len(),
            modified,
            backend.key,
            self.template.id,
            self.quality.key(),
            self.resolution.key(),
            window_key
        );
        Some(EstimateRequest {
            key,
            ffmpeg: self.ffmpeg_cmd.clone(),
            source: first.path.clone(),
            backend_key: backend.key.to_string(),
            template_id: self.template.id.to_string(),
            quality: self.quality,
            resolution: self.resolution,
            window,
        })
    }

    /// Poll the background trial encoder. While a debounce timer or trial is
    /// alive the frame clock stays awake so its result appears promptly even
    /// when the pointer is still.
    fn poll_estimate(&mut self, ctx: &egui::Context) {
        let desired = self.draft_estimate_request();
        self.estimator.update(desired, Instant::now());
        if self.estimator.is_busy() {
            ctx.request_repaint();
        }
    }

    fn log_encoder_info(&mut self) {
        let Some(backend) = self.backend() else { return };
        let lang = self.lang;
        let template = self.template;
        let codec = tf(lang, "log_encoder_codec", &[("codec", backend.codec)]);
        let args = build_video_args_for(backend.key, self.quality, self.prores_profile, Resolution::Source);
        // Everything between "-c:v <name>" and the fixed trailing "-g 240".
        let specific: Vec<String> = args.iter().skip(2).take(args.len().saturating_sub(4)).cloned().collect();
        let qtext = specific.join(" ");
        let qline = tf(lang, "log_quality_args", &[("args", &qtext)]);
        let value = match self.resolution.size() {
            Some((w, h)) => tf(
                lang,
                "log_resolution_target",
                &[
                    ("label", tr(lang, self.resolution.label_key())),
                    ("w", &w.to_string()),
                    ("h", &h.to_string()),
                    ("filter", &scale_filter(self.resolution).unwrap_or_default()),
                ],
            ),
            None => tf(lang, "log_resolution_source", &[]),
        };
        let rline = tf(lang, "log_resolution", &[("value", &value)]);
        let tail = staged_common_args(template, self.quality);
        let cline = tf(lang, "log_common_args", &[("args", &tail.join(" "))]);
        for line in [codec, qline, rline, cline] {
            self.log(line, LogTone::Normal);
        }
    }

    // ---------------------------------------------------------------- list model

    /// Single import gate for every entry point (file picker, drop, Explorer
    /// verb, command line, list.txt). Non-video picks are counted and reported
    /// instead of silently vanishing; missing files are left to `prepare_batch`
    /// so the user sees a precise "which source disappeared" message.
    fn add_paths(&mut self, paths: Vec<String>) -> AddReport {
        let mut report = AddReport::default();
        let mut known: HashSet<String> = self.queue.iter().map(|f| f.path.to_lowercase()).collect();
        for raw in paths {
            let path = clean_path(&raw);
            if path.is_empty() {
                continue;
            }
            if !naming::is_video_path(Path::new(&path)) {
                report.skipped_unsupported += 1;
                continue;
            }
            let key = path.to_lowercase();
            if known.contains(&key) {
                report.duplicates += 1;
                continue;
            }
            known.insert(key);
            let id = self.next_item_id;
            self.next_item_id += 1;
            self.queue.push(FileItem::from_path(id, path));
            self.attach_discovered_subtitles(id, &self.queue.last().unwrap().path.clone());
            report.added += 1;
        }
        if report.added > 0 {
            self.preview_dirty = true;
            self.completion = None;
        }
        report
    }

    /// Shared visible feedback for imports that skipped unsupported files.
    fn report_add_feedback(&mut self, rep: AddReport, status_text: String) {
        self.set_status(status_text);
        if rep.skipped_unsupported > 0 {
            if rep.added == 0 {
                let body = tf(
                    self.lang,
                    "no_video_body",
                    &[("skipped", &rep.skipped_unsupported.to_string()), ("exts", naming::VIDEO_EXTS_DISPLAY)],
                );
                self.set_notice(NoticeKind::Warn, self.t("no_video_title").into(), body);
            } else {
                let notice_body = tf(
                    self.lang,
                    "no_video_body",
                    &[("skipped", &rep.skipped_unsupported.to_string()), ("exts", naming::VIDEO_EXTS_DISPLAY)],
                );
                self.set_notice(NoticeKind::Info, self.t("no_video_title").into(), notice_body);
            }
        } else {
            self.notice = None;
        }
    }

    /// Recompute the planned output path for every pending row (used if that
    /// attempt fails; pending rows themselves display their source path).
    /// Skipped while a batch runs: those paths were latched when it started,
    /// and editing the output folder mid-run only applies to added files.
    fn refresh_preview(&mut self) {
        if !self.preview_dirty || self.is_busy() {
            return;
        }
        let sources: Vec<String> = self.queue.iter().map(|f| f.path.clone()).collect();
        let dir = clean_path(&settings::resolve_output_dir(&self.output_text));
        let ext = p0::output_extension(self.template, self.output_content, self.audio_format);
        let custom_name = self.now_params().custom_name;
        let plan = naming::plan_outputs_named(&sources, &dir, self.effective_file_name_mode(), ext, &custom_name);
        for (item, (_, dst)) in self.queue.iter_mut().zip(plan.into_iter()) {
            item.planned = Some(dst);
        }
        self.preview_dirty = false;
    }

    fn reset_rows(&mut self) {
        for f in &mut self.queue {
            f.status = RowStatus::Pending;
            f.expanded = false;
        }
    }

    /// Look up a file by its stable id across the draft, the live batch and
    /// stored task outcomes. The footer needs finished rows' final status (a
    /// failure must not count as completed work).
    fn find_item(&self, id: ItemId) -> Option<&FileItem> {
        self.queue
            .iter()
            .chain(self.active_items.iter())
            .chain(self.task_results.values().flat_map(|files| files.iter()))
            .find(|f| f.id == id)
    }

    fn set_notice(&mut self, kind: NoticeKind, title: String, body: String) {
        self.notice = Some(Notice { kind, title, body });
    }

    fn set_status(&mut self, text: String) {
        self.status_text = text;
    }

    fn add_files_dialog(&mut self) {
        let picked = rfd::FileDialog::new()
            .set_title(self.t("fd_select_videos"))
            .add_filter(self.t("fd_video_files"), &["mp4", "mov", "mkv", "avi", "wmv", "flv", "webm", "m4v", "mts", "m2ts"])
            .add_filter(self.t("fd_all_files"), &["*"])
            .pick_files();
        let Some(paths) = picked else { return };
        let paths: Vec<String> = paths.into_iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let rep = self.add_paths(paths);
        let total = self.queue.len();
        let status = if rep.skipped_unsupported > 0 && rep.added > 0 {
            tf(self.lang, "status_added_with_skipped", &[("added", &rep.added.to_string()), ("skipped", &rep.skipped_unsupported.to_string())])
        } else {
            tf(self.lang, "status_added_files", &[("n", &rep.added.to_string()), ("total", &total.to_string())])
        };
        self.report_add_feedback(rep, status);
        let line = tf(self.lang, "log_added_files", &[("n", &rep.added.to_string())]);
        self.log_normal(line);
    }

    fn add_folder_dialog(&mut self) {
        let Some(folder) = rfd::FileDialog::new().set_title(self.t("fd_select_folder")).pick_folder() else { return };
        let folder = folder.to_string_lossy().into_owned();
        let videos = videos_in_folder(&folder);
        let rep = self.add_paths(videos);
        let status = tf(self.lang, "status_added_folder", &[("n", &rep.added.to_string())]);
        self.set_status(status);
        let line = tf(self.lang, "log_added_folder", &[("path", &folder), ("n", &rep.added.to_string())]);
        self.log_normal(line);
        self.notice = None;
    }

    fn load_list_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title(self.t("fd_select_list"))
            .add_filter(self.t("fd_text_files"), &["txt"])
            .add_filter(self.t("fd_all_files"), &["*"])
            .pick_file()
        else {
            return;
        };
        let path = path.to_string_lossy().into_owned();
        let _ = self.load_list_file(&path);
    }

    fn load_list_file(&mut self, path: &str) -> Result<usize, String> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                let body = tf(self.lang, "mb_load_failed", &[("err", &err.to_string())]);
                self.set_notice(NoticeKind::Error, self.t("mb_error_title").into(), body.clone());
                return Err(body);
            }
        };
        let text = match decode_list_text(&bytes) {
            Ok(text) => text,
            Err(()) => {
                let body = self.t("list_not_utf8").to_string();
                self.set_notice(NoticeKind::Error, self.t("mb_error_title").into(), body.clone());
                return Err(body);
            }
        };
        let base = Path::new(path).parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let mut entries = Vec::new();
        let mut missing = 0usize;
        for raw in text.lines() {
            let line = raw.trim().trim_matches('"').trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let joined = if Path::new(line).is_absolute() {
                PathBuf::from(line)
            } else {
                base.join(line)
            };
            if joined.is_file() {
                entries.push(joined.to_string_lossy().into_owned());
            } else {
                missing += 1;
            }
        }
        let rep = self.add_paths(entries);
        let status = if missing > 0 {
            tf(self.lang, "status_loaded_list_skipped", &[("added", &rep.added.to_string()), ("missing", &missing.to_string())])
        } else {
            tf(self.lang, "status_loaded_files", &[("n", &rep.added.to_string()), ("path", path)])
        };
        self.set_status(status);
        if rep.added == 0 && missing > 0 {
            let body = tf(self.lang, "status_loaded_list_skipped", &[("added", &"0"), ("missing", &missing.to_string())]);
            self.set_notice(NoticeKind::Warn, self.t("no_video_title").into(), body);
        } else {
            self.notice = None;
        }
        let line = tf(self.lang, "log_loaded_list", &[("path", path), ("n", &rep.added.to_string())]);
        self.log_normal(line);
        Ok(rep.added)
    }

    fn handle_drop(&mut self, paths: Vec<String>) {
        let mut total = AddReport::default();
        for raw in paths {
            let path = raw.trim().trim_matches('"').to_string();
            let p = Path::new(&path);
            if p.is_dir() {
                let videos = videos_in_folder(&path);
                let rep = self.add_paths(videos);
                let line = tf(self.lang, "log_dropped_folder", &[("path", &path), ("n", &rep.added.to_string())]);
                self.log_normal(line);
                total.added += rep.added;
                total.duplicates += rep.duplicates;
            } else {
                if path.to_lowercase().ends_with(".txt") {
                    let before = self.queue.len();
                    let _ = self.load_list_file(&path);
                    total.added += self.queue.len().saturating_sub(before);
                    continue;
                }
                // Everything not a folder goes through the same extension gate
                // so a dragged subtitle/cover image is never silently dropped.
                let rep = self.add_paths(vec![path]);
                total.added += rep.added;
                total.duplicates += rep.duplicates;
                total.skipped_unsupported += rep.skipped_unsupported;
            }
        }
        let status = if total.skipped_unsupported > 0 && total.added > 0 {
            tf(self.lang, "status_added_with_skipped", &[("added", &total.added.to_string()), ("skipped", &total.skipped_unsupported.to_string())])
        } else {
            tf(self.lang, "status_added_drop", &[("n", &total.added.to_string()), ("total", &self.queue.len().to_string())])
        };
        self.report_add_feedback(total, status);
        let line = tf(self.lang, "log_drop_complete", &[("n", &total.added.to_string())]);
        self.log_normal(line);
    }

    /// Add videos chosen through Explorer's right-click verb. Called once for
/// the initial files when this process won the launch election, and again
/// whenever another invocation of the verb forwards its selected file here.
/// All of them join this window's live draft without starting a conversion.
fn handle_shell_open_paths(&mut self, paths: Vec<String>) {
        let videos: Vec<String> = paths.iter().map(|raw| clean_path(raw)).collect();
        let rep = self.add_paths(videos);
        let added = rep.added;
        let duplicates = rep.duplicates;
        let total = self.queue.len();
        // On a fully duplicate hand-off `added` is zero; name how many of the
        // freshly selected files were already present instead of saying "0".
        let selected_existing = if added > 0 { added } else { duplicates };
        let n = selected_existing.to_string();
        let total_text = total.to_string();
        let key = if added > 0 { "status_shell_open" } else { "status_shell_open_duplicate" };
        let line = tf(self.lang, key, &[("n", &n), ("total", &total_text)]);
        self.set_status(line.clone());
        if added > 0 {
            self.log_normal(line);
        }
        if rep.skipped_unsupported > 0 {
            let body = tf(
                self.lang,
                "no_video_body",
                &[("skipped", &rep.skipped_unsupported.to_string()), ("exts", naming::VIDEO_EXTS_DISPLAY)],
            );
            self.set_notice(NoticeKind::Warn, self.t("no_video_title").into(), body);
        } else if added > 0 {
            self.notice = None;
        }
    }

    /// Drain files forwarded by other right-click invocations into the draft.
    /// Runs before drawing so they appear in this frame; brings a minimized or
    /// background window forward because the user just asked it to open files.
    fn poll_shell_open(&mut self, ctx: &egui::Context) {
        let mut incoming = Vec::new();
        if let Some(inbox) = &self.shell_inbox {
            while let Ok(path) = inbox.try_recv() {
                incoming.push(path);
            }
        }
        if incoming.is_empty() {
            return;
        }
        self.handle_shell_open_paths(incoming);
        // Only un-minimize when actually minimized. Sending Restore to an
        // already normal window makes some Windows builds shift its position.
        if ctx.input(|i| i.viewport().minimized == Some(true)) {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        }
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn handle_initial_paths(&mut self, args: Vec<String>) {
        let mut videos = Vec::new();
        for raw in args {
            let path = raw.trim().trim_matches('"').to_string();
            let p = Path::new(&path);
            if p.is_dir() {
                let line = tf(self.lang, "log_initial_folder", &[("path", &path)]);
                self.log_normal(line);
                videos.extend(videos_in_folder(&path));
            } else if path.to_lowercase().ends_with(".txt") {
                let _ = self.load_list_file(&path);
            } else {
                videos.push(path);
            }
        }
        let rep = self.add_paths(videos);
        let status = tf(self.lang, "status_loaded_cmdline", &[("n", &rep.added.to_string())]);
        self.report_add_feedback(rep, status);
    }

    fn remove_selected(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        if self.selected.is_empty() {
            self.set_status(self.t("status_nothing_selected").into());
            return;
        }
        let mut indices: Vec<usize> = self.selected.iter().copied().collect();
        indices.sort_unstable();
        let removed = indices.len();
        let removed_ids: Vec<ItemId> = indices.iter().filter_map(|i| self.queue.get(*i).map(|f| f.id)).collect();
        for idx in indices.into_iter().rev() {
            if idx < self.queue.len() {
                self.queue.remove(idx);
            }
        }
        self.extras_forget_ids(removed_ids.iter());
        self.selected.clear();
        self.focus_idx = None;
        self.anchor_idx = None;
        self.preview_dirty = true;
        let status = tf(self.lang, "status_removed", &[("n", &removed.to_string()), ("total", &self.queue.len().to_string())]);
        self.set_status(status);
        let line = tf(self.lang, "log_removed", &[("n", &removed.to_string())]);
        self.log_normal(line);
        self.completion = None;
        if self.queue.is_empty() {
            self.reset_draft_naming();
        }
    }

    /// "Clear queue" empties only the pending queue. Anything already finished
    /// stays in the completed list as history.
    fn clear_queue(&mut self) {
        let ids: Vec<ItemId> = self.queue.iter().map(|f| f.id).collect();
        self.queue.clear();
        self.extras_forget_ids(ids.iter());
        self.selected.clear();
        self.focus_idx = None;
        self.anchor_idx = None;
        self.preview_dirty = false;
        self.completion = None;
        self.reset_draft_naming();
        self.set_status(self.t("status_queue_cleared").into());
    }

    // ---------------------------------------------------------------- batching

    /// Whether the primary Start button is enabled. A non-empty draft is a
    /// valid one-click start target: it is sealed into a snapshot first.
    fn transport_start_enabled(&self) -> bool {
        self.editing.is_none()
            && self.trim_dialog.is_none()
            && self.subtitle_dialog.is_none()
            && !self.is_updating()
            && (!self.queue.is_empty() || self.tasks.has_checked_runnable())
    }

    /// One-click Start: seal a non-empty draft through the normal snapshot
    /// path, then run all checked tasks. If the encoder probe has not yet
    /// confirmed a usable backend, `seal_draft_task` defers and resumes
    /// automatically from `poll_probe`.
    fn start_transport(&mut self, ctx: &egui::Context) {
        if self.lifecycle != Lifecycle::Stopped {
            return;
        }
        if !self.queue.is_empty() && self.seal_draft_task(true).is_none() {
            return;
        }
        self.begin_batch(ctx);
    }

    /// Start the checked tasks in queue order. Only sealed tasks run; an
    /// un-enqueued draft is called out instead of silently running.
    fn begin_batch(&mut self, ctx: &egui::Context) {
        if self.is_busy() {
            self.set_notice(NoticeKind::Info, self.t("mb_busy_title").into(), self.t("mb_busy_msg").into());
            return;
        }
        if self.trim_dialog.is_some() || self.subtitle_dialog.is_some() {
            self.set_notice(NoticeKind::Info, self.t("finish_dialog_title").into(), self.t("finish_dialog_body").into());
            return;
        }
        if self.editing.is_some() {
            self.set_notice(NoticeKind::Info, self.t("editing_banner").into(), self.t("finish_edit_before_start").into());
            return;
        }
        if self.is_updating() {
            self.set_notice(NoticeKind::Info, self.t("update_running_title").into(), self.t("update_running_msg").into());
            return;
        }
        if !self.queue.is_empty() {
            self.set_notice(NoticeKind::Warn, self.t("draft_pending_title").into(), self.t("draft_pending_body").into());
            return;
        }
        if !self.tasks.has_checked_runnable() {
            self.set_notice(NoticeKind::Warn, self.t("no_tasks_queued_title").into(), self.t("no_tasks_queued_body").into());
            return;
        }
        self.lifecycle = Lifecycle::Running;
        self.run_info = Some(RunInfo {
            finished_tasks: 0,
            done_files: 0,
            failed_files: 0,
            elapsed: 0.0,
            active_since: Some(Instant::now()),
        });
        self.completion = None;
        self.has_errors = false;
        self.copied_at = None;
        self.notice = None;
        self.selected.clear();
        self.focus_idx = None;
        self.anchor_idx = None;
        self.template_menu_open = false;
        self.task_menu_open = false;
        self.set_status(self.t("processing_status").into());
        if !self.dispatch_next_task(ctx) {
            self.finish_run(ctx, false);
        }
        ctx.request_repaint();
    }

    fn log_output_plan(&mut self, sources: &[String], finals: &[String], output_dir: &str) {
        let lang = self.lang;
        let line = tf(lang, "log_output_dir", &[("path", output_dir)]);
        self.log_normal(line);
        let out_key = norm_key(output_dir);
        if !output_dir.is_empty() && sources.iter().all(|s| norm_key(&parent_dir(s)) == out_key) {
            let warn = tf(lang, "log_output_overwrites", &[]);
            self.log(warn, LogTone::Dim);
        }
        for (src, dst) in sources.iter().zip(finals.iter()) {
            let line = tf(lang, "log_output_planned", &[("src", src), ("dst", dst)]);
            self.log_normal(line);
        }
    }

    /// Whole-batch pause: freeze the live FFmpeg children in place. No
    /// graceful exit, checkpoint flush or restarted encoder is involved.
    fn pause_batch(&mut self, ctx: &egui::Context) {
        if self.lifecycle != Lifecycle::Running {
            return;
        }
        let Some(batch) = &mut self.batch else { return };
        if batch.phase != BatchPhase::Running || batch.stopping {
            return;
        }
        let result = match &batch.control {
            Some(control) => control.pause(),
            None => Err("no live encoder control".to_string()),
        };
        match result {
            Ok(()) => {
                batch.pause_timer();
                batch.phase = BatchPhase::Paused;
                for i in 0..batch.displayed.len() {
                    batch.fractions[i] = batch.displayed[i];
                }
                if let Some(info) = &mut self.run_info {
                    if let Some(t) = info.active_since.take() {
                        info.elapsed += t.elapsed().as_secs_f64();
                    }
                }
                self.lifecycle = Lifecycle::Paused;
                let frozen = batch.control.as_ref().map(|c| c.active_pids().len()).unwrap_or(0).to_string();
                let line = tf(self.lang, "log_pause_complete", &[("n", &frozen)]);
                self.log(line, LogTone::Normal);
                self.log(self.t("log_pause_memory_note").to_string(), LogTone::Dim);
                self.set_status(self.t("paused").into());
                self.notice = None;
            }
            Err(err) => {
                let line = tf(self.lang, "log_pause_failed", &[("err", &err)]);
                self.log(line.clone(), LogTone::Bad);
                self.set_notice(NoticeKind::Error, self.t("pause_failed_title").into(), line);
            }
        }
        ctx.request_repaint();
    }

    /// Stop from the transport. It is always immediate and returns the queue to
    /// the stopped-editable state once the worker acknowledges.
    fn request_stop(&mut self, ctx: &egui::Context) {
        self.stop_batch(ctx);
    }

    fn stop_batch(&mut self, ctx: &egui::Context) {
        if let Some(batch) = &mut self.batch {
            let was_paused = batch.phase == BatchPhase::Paused;
            if let Some(control) = &batch.control {
                control.stop();
            }
            batch.stopping = true;
            let line = tf(self.lang, if was_paused { "log_paused_discarded" } else { "log_stop_requested" }, &[]);
            self.set_status(self.t("stopping").into());
            self.log(line, LogTone::Dim);
        } else if self.lifecycle != Lifecycle::Stopped {
            self.finish_run(ctx, true);
        }
        ctx.request_repaint();
    }

    /// Unfreeze the exact encoder processes that pause suspended. No disk
    /// manifest, no respawn and no progress reset.
    fn resume_batch(&mut self, ctx: &egui::Context) {
        if self.lifecycle != Lifecycle::Paused {
            return;
        }
        if let Some(run) = &mut self.batch {
            if run.phase != BatchPhase::Paused || run.stopping {
                return;
            }
            let result = match &run.control {
                Some(control) => control.resume(),
                None => Err("no live encoder control".to_string()),
            };
            match result {
                Ok(()) => {
                    run.phase = BatchPhase::Running;
                    run.stopping = false;
                    run.resume_timer();
                    self.lifecycle = Lifecycle::Running;
                    if let Some(info) = &mut self.run_info {
                        if info.active_since.is_none() {
                            info.active_since = Some(Instant::now());
                        }
                    }
                    self.notice = None;
                    self.completion = None;
                    self.set_status(self.t("processing_status").into());
                    let line = tf(self.lang, "log_resume_requested", &[]);
                    self.log(line, LogTone::Accent);
                }
                Err(err) => {
                    let line = tf(self.lang, "log_resume_failed", &[("err", &err)]);
                    self.log(line.clone(), LogTone::Bad);
                    self.set_notice(NoticeKind::Error, self.t("resume_failed_title").into(), line);
                }
            }
        } else {
            self.lifecycle = Lifecycle::Running;
            if let Some(info) = &mut self.run_info {
                if info.active_since.is_none() {
                    info.active_since = Some(Instant::now());
                }
            }
            self.set_status(self.t("processing_status").into());
            if !self.dispatch_next_task(ctx) {
                // No remaining work.
                let stopped = false;
                self.finish_run(ctx, stopped);
            }
        }
        ctx.request_repaint();
    }

    fn poll_worker(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        if let Some(rx) = &self.worker_rx {
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
        }
        if events.is_empty() {
            return;
        }
        let lang = self.lang;
        for ev in events {
            match ev {
                WorkerEvent::FileStarted { batch_id, idx } => {
                    let Some(batch) = self.batch.as_ref().filter(|b| b.id == batch_id) else { continue };
                    let Some(id) = batch.item_ids.get(idx).copied() else { continue };
                    let saved_pct = if batch.fractions.get(idx).copied().unwrap_or(0.0) > 0.0 {
                        Some(batch.fractions[idx] * 100.0)
                    } else {
                        Some(0.0)
                    };
                    let Some(file) = self.active_items.iter_mut().find(|f| f.id == id) else { continue };
                    file.status = RowStatus::Running { pct: saved_pct, eta: None, finalizing: false };
                    file.expanded = false;
                    file.auto_color = None;
                    let path = file.path.clone();
                    let line = tf(lang, "log_queued", &[("path", &path)]);
                    self.log_normal(line);
                }
                WorkerEvent::ColorAdapted { batch_id, idx, source } => {
                    let Some(batch) = self.batch.as_ref().filter(|b| b.id == batch_id) else { continue };
                    let Some(id) = batch.item_ids.get(idx).copied() else { continue };
                    let Some(file) = self.active_items.iter_mut().find(|f| f.id == id) else { continue };
                    file.auto_color = Some(source);
                    let path = file.path.clone();
                    let line = tf(lang, "log_color_adapted", &[("kind", source.label()), ("path", &path)]);
                    self.log_normal(line);
                }
                WorkerEvent::FileProgress { batch_id, idx, pct, eta, .. } => {
                    let Some(batch) = &mut self.batch else { continue };
                    if batch.id != batch_id || idx >= batch.fractions.len() {
                        continue;
                    }
                    if batch.phase == BatchPhase::Paused {
                        continue;
                    }
                    let Some(&id) = batch.item_ids.get(idx) else { continue };
                    if let Some(p) = pct {
                        // Stages report into disjoint ranges (sidecar 0–3%,
                        // picture 3–97%, finalizing 100%). Ignore any late or
                        // out-of-order lower tick so the ruler never rewinds.
                        let next = (p / 100.0).clamp(0.0, 1.0);
                        if next > batch.fractions[idx] {
                            batch.fractions[idx] = next;
                        }
                    }
                    let overall_pct = batch.fractions[idx] * 100.0;
                    let Some(file) = self.active_items.iter_mut().find(|f| f.id == id) else { continue };
                    if matches!(file.status, RowStatus::Running { finalizing: true, .. }) {
                        continue;
                    }
                    file.status = RowStatus::Running { pct: Some(overall_pct), eta, finalizing: false };
                }
                WorkerEvent::FileFinalizing { batch_id, idx } => {
                    let Some(batch) = &mut self.batch else { continue };
                    if batch.id != batch_id || idx >= batch.fractions.len() {
                        continue;
                    }
                    if batch.phase == BatchPhase::Paused {
                        continue;
                    }
                    let Some(&id) = batch.item_ids.get(idx) else { continue };
                    batch.fractions[idx] = 1.0;
                    let Some(file) = self.active_items.iter_mut().find(|f| f.id == id) else { continue };
                    file.status = RowStatus::Running { pct: Some(100.0), eta: None, finalizing: true };
                    let path = file.path.clone();
                    let container = batch.template.container.display();
                    let line = tf(lang, "log_finalizing", &[("path", &path), ("container", container)]);
                    self.log(line, LogTone::Dim);
                }
                WorkerEvent::FileFinished { batch_id, idx, outcome } => {
                    let Some(batch) = &mut self.batch else { continue };
                    if batch.id != batch_id || idx >= batch.fractions.len() {
                        continue;
                    }
                    let Some(&id) = batch.item_ids.get(idx) else { continue };
                    let task_id = batch.task_id;
                    let Some(pos) = self.active_items.iter().position(|f| f.id == id) else { continue };
                    let source = self.active_items[pos].path.clone();
                    match outcome {
                        FileOutcome::Done { final_path } => {
                            batch.finished += 1;
                            batch.succeeded += 1;
                            batch.fractions[idx] = 1.0;
                            batch.displayed[idx] = 1.0;
                            let file = &mut self.active_items[pos];
                            file.status = RowStatus::Done { final_path: final_path.clone() };
                            file.expanded = false;
                            if let Some(info) = &mut self.run_info {
                                info.done_files += 1;
                            }
                            let line = tf(lang, "log_done", &[("path", &final_path)]);
                            self.log(line, LogTone::Good);
                        }
                        FileOutcome::Failed { kind, detail } => {
                            batch.finished += 1;
                            batch.failed += 1;
                            batch.fractions[idx] = 0.0;
                            batch.displayed[idx] = 0.0;
                            let (log_text, row_detail) = match &kind {
                                FailKind::SpawnMissing => {
                                    (tf(lang, "log_ffmpeg_missing", &[("path", &source)]), detail.clone())
                                }
                                FailKind::SpawnOther(err) | FailKind::TargetSize(err) | FailKind::ColorUnsupported(err) => {
                                    let base = tf(lang, "log_failed", &[("path", &source)]);
                                    (format!("{base}\n{err}"), err.clone())
                                }
                                FailKind::Exit(code) => {
                                    let base = tf(lang, "log_failed", &[("path", &source)]);
                                    let full = if detail.is_empty() { base } else { format!("{base}\n{detail}") };
                                    let rd = if detail.is_empty() {
                                        tf(lang, "err_exit", &[("code", &code.to_string())])
                                    } else {
                                        detail.clone()
                                    };
                                    (full, rd)
                                }
                                FailKind::Replace(err) => {
                                    let line = tf(lang, "log_replace_failed", &[("path", &source), ("err", err)]);
                                    (line, err.clone())
                                }
                            };
                            let row_detail = if row_detail.trim().is_empty() { source.clone() } else { row_detail };
                            let reason = Some(classify_worker_failure(&kind, &row_detail));
                            let file = &mut self.active_items[pos];
                            file.status = RowStatus::Failed { detail: row_detail, reason };
                            file.expanded = false;
                            if let Some(info) = &mut self.run_info {
                                info.failed_files += 1;
                            }
                            // A new failure gives its warning badge one short
                            // shake; repeated failures retrigger it once each.
                            self.task_alerts.insert(task_id, Instant::now());
                            self.log(log_text, LogTone::Bad);
                        }
                        FileOutcome::Canceled => {
                            batch.fractions[idx] = 0.0;
                            batch.displayed[idx] = 0.0;
                            let file = &mut self.active_items[pos];
                            file.status = RowStatus::Pending;
                            file.expanded = false;
                            let line = tf(lang, "log_canceled", &[("path", &source)]);
                            self.log(line, LogTone::Dim);
                        }
                    }
                }
                WorkerEvent::AllFinished { batch_id, stopped } => {
                    if self.batch.as_ref().map(|b| b.id) != Some(batch_id) {
                        continue;
                    }
                    let Some(mut run) = self.batch.take() else { continue };
                    run.pause_timer();
                    let task_id = run.task_id;
                    let was_stopped = stopped || run.stopping;
                    run.control.take();
                    self.worker_rx = None;
                    if was_stopped {
                        self.archive_active_task(task_id, true);
                        self.finish_run(ctx, true);
                    } else {
                        self.archive_active_task(task_id, false);
                        if let Some(info) = &mut self.run_info {
                            info.finished_tasks += 1;
                        }
                        if self.lifecycle == Lifecycle::Running {
                            if !self.dispatch_next_task(ctx) {
                                self.finish_run(ctx, false);
                            }
                        }
                        // If the user paused exactly as the task ended, stay
                        // paused with no active batch; Resume dispatches next.
                    }
                    ctx.request_repaint();
                }
            }
        }
        ctx.request_repaint();
    }

    // ---------------------------------------------------------------- settings / actions

    fn apply_action(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::AddFiles => self.add_files_dialog(),
            Action::AddFolder => self.add_folder_dialog(),
            Action::LoadList => self.load_list_dialog(),
            Action::ClearQueue => self.clear_queue(),
            Action::RemoveSelected => self.remove_selected(),
            Action::ClearSelection => {
                self.selected.clear();
                self.focus_idx = None;
                self.anchor_idx = None;
            }
            Action::Start => self.start_transport(ctx),
            Action::Stop => self.request_stop(ctx),
            Action::Pause => self.pause_batch(ctx),
            Action::Resume => self.resume_batch(ctx),
            Action::ToggleTheme => {
                self.theme = self.theme.toggled();
                self.pal = theme::palette(self.theme);
                theme::install_style(ctx, self.theme);
                ctx.send_viewport_cmd(ViewportCommand::SetTheme(match self.theme {
                    ThemeKind::Dark => egui::SystemTheme::Dark,
                    ThemeKind::Light => egui::SystemTheme::Light,
                }));
                let _ = self.persist_preference(settings::Preference::Theme(self.theme.key().to_string()));
                ctx.request_repaint();
            }
            Action::SetLang(lang) => {
                if lang != self.lang {
                    self.lang = lang;
                    theme::install_fonts(ctx, lang);
                    let _ = self.persist_preference(settings::Preference::Language(lang.key().to_string()));
                    ctx.request_repaint();
                }
            }
            Action::ShowLog => {
                if self.log_window_open {
                    // Already open (possibly behind the main window or
                    // minimized): raise it instead of creating a duplicate.
                    ctx.send_viewport_cmd_to(log_viewport_id(), ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd_to(log_viewport_id(), ViewportCommand::Focus);
                } else {
                    self.log_window_open = true;
                    self.log_focus_pending = true;
                    self.log_native_theme = None;
                    self.log_stick = true;
                }
                ctx.request_repaint();
            }
            Action::ShowSettings => {
                self.settings_dialog = true;
                ctx.request_repaint();
            }
            Action::CloseSettings => {
                self.settings_dialog = false;
                ctx.request_repaint();
            }
            Action::SetNotifyOnSuccess(enabled) => {
                if self.notify_on_success == enabled {
                    return;
                }
                self.notify_on_success = enabled;
                let _ = self.persist_preference(settings::Preference::NotifyOnSuccess(enabled));
                ctx.request_repaint();
            }
            Action::SetNotifyVolume(percent) => {
                if self.set_notify_volume(percent, true) {
                    ctx.request_repaint();
                }
            }
            Action::SetUiScale(scale) => {
                if self.ui_scale == scale {
                    return;
                }
                let old_factor = self.ui_scale.factor();
                let new_factor = scale.factor();
                let target = if new_factor > old_factor {
                    self.magnification_target(ctx, old_factor, new_factor)
                } else {
                    None
                };
                self.ui_scale = scale;
                ctx.set_zoom_factor(new_factor);
                self.scale_resize = Some(PendingScaleResize { target, sent_at: None });
                let _ = self.persist_preference(settings::Preference::UiScale(scale));
                ctx.request_repaint();
            }
            Action::SetVerifyOutputIntegrity(enabled) => {
                if self.verify_output_integrity == enabled {
                    return;
                }
                self.verify_output_integrity = enabled;
                let _ = self.persist_preference(settings::Preference::VerifyOutputIntegrity(enabled));
                ctx.request_repaint();
            }
            Action::SetContextMenu(enabled) => {
                if self.context_menu_enabled == enabled {
                    return;
                }
                // The registry is the source of truth for whether Explorer
                // shows the verb. Only change the visible toggle and saved
                // preference after Windows accepts the whole operation.
                let synced = std::env::current_exe()
                    .map_err(|e| e.to_string())
                    .and_then(|exe| shell_integration::sync_context_menu(&exe, enabled));
                match synced {
                    Ok(()) => {
                        self.context_menu_enabled = enabled;
                        let _ = self.persist_preference(settings::Preference::ContextMenu(enabled));
                    }
                    Err(err) => {
                        self.log(format!("Right-click menu: {err}"), LogTone::Bad);
                        let title = self.t("context_menu_error_title").to_string();
                        let body = tf(self.lang, "context_menu_error_body", &[("error", &err)]);
                        self.set_notice(NoticeKind::Warn, title, body);
                    }
                }
                ctx.request_repaint();
            }
            Action::CopyLog => {
                let text: String = self.log.iter().map(LogLine::plain).collect::<Vec<_>>().join("\n");
                ctx.copy_text(text);
                self.copied_at = Some(Instant::now());
            }
            Action::ClearLog => {
                self.log.clear();
                self.has_errors = false;
                self.copied_at = None;
                self.log_stick = true;
            }
            Action::DismissNotice => self.notice = None,
            Action::OpenOutputFolder => {
                let dir = clean_path(&settings::resolve_output_dir(&self.output_text));
                (self.open_folder)(&dir);
            }
            Action::ChooseOutput => {
                let current = self.output_text.trim().to_string();
                let start = if current.is_empty() {
                    self.queue.first().map(|f| f.folder.clone()).unwrap_or_else(settings::default_output_dir)
                } else {
                    current
                };
                let mut dialog = rfd::FileDialog::new().set_title(self.t("fd_select_output"));
                if Path::new(&start).is_dir() {
                    dialog = dialog.set_directory(&start);
                }
                if let Some(folder) = dialog.pick_folder() {
                    let folder = clean_path(&folder.to_string_lossy());
                    self.output_text = folder.clone();
                    self.preview_dirty = true;
                    self.refresh_preview();
                    let line = tf(self.lang, "log_output_dir", &[("path", &folder)]);
                    self.log_normal(line);
                    self.notice = None;
                    self.flush_output_dir_preference();
                }
            }
            Action::ResetOutput => {
                self.output_text = settings::default_output_dir();
                self.preview_dirty = true;
                self.notice = None;
                self.flush_output_dir_preference();
            }
            Action::SelectBackend(key) => {
                if self.probe_state(key) != ProbeState::Available {
                    return;
                }
                if backend_by_key(key).map(|b| b.video) != Some(self.template.video) {
                    return;
                }
                if self.selected_backend == Some(key) {
                    return;
                }
                self.selected_backend = Some(key);
                if let Some(backend) = backend_by_key(key) {
                    let line = tf(self.lang, "log_encoder_switched", &[("label", backend.label)]);
                    self.log(line, LogTone::Accent);
                }
                self.log_encoder_info();
            }
            Action::RedetectEncoders => self.redetect_backends(ctx),
            Action::SelectTemplate(next) => {
                if self.template.id == next.id {
                    self.template_menu_open = false;
                    return;
                }
                let previous_codec = self.template.video;
                let copy_active = self.output_content == OutputContent::Separate && self.copy_video_stream;
                self.pending_seal_after_probe = None;
                self.template = next;
                self.template_menu_open = false;
                // Target-size mode does not exist for ProRes (intra-only,
                // profile-driven, no bitrate target). Leaving it restores the
                // remembered quality tier for the new lossy template.
                if next.video == VideoCodec::ProRes && self.clear_target_size_mode() {
                    self.log_normal(tr(self.lang, "log_target_size_cleared"));
                }
                // Encoder keys are codec-specific. Staying on the same codec
                // (AV1 MP4 -> AV1 MKV) keeps the chosen backend; switching
                // codecs auto-selects the first already-probed available one.
                if previous_codec != next.video {
                    self.selected_backend = self.preferred_backend(next.video);
                    if !self.codec_probe_done(next.video) {
                        // Already probed at launch: reuse that verdict. Still
                        // queued in the background sweep: jump to the front
                        // so this switch waits at most for the codec already
                        // in flight, never for the rest of the sweep.
                        self.request_codec_probe(next.video);
                    }
                }
                if copy_active {
                    // Only the target container and audio recipe change while
                    // video is stream-copied. Do not announce an encoder that
                    // will not run. The backend selection is still kept up to
                    // date underneath for the moment the switch is turned off.
                    let line = tf(self.lang, "log_copy_container_switched", &[("container", next.container.display())]);
                    self.log(line, LogTone::Accent);
                } else {
                    let target = next.label();
                    let line = tf(self.lang, "log_template_switched", &[("target", &target)]);
                    self.log(line, LogTone::Accent);
                    if previous_codec != next.video {
                        if let Some(b) = self.backend() {
                            let line = tf(self.lang, "log_acceleration", &[("label", b.label)]);
                            self.log(line, LogTone::Accent);
                        }
                    }
                    if self.backend().is_some() {
                        self.log_encoder_info();
                    }
                }
                ctx.request_repaint();
            }
            Action::SetProResProfile(profile) => {
                if self.prores_profile == profile {
                    return;
                }
                self.prores_profile = profile;
                let line = tf(self.lang, "log_profile_switched", &[("label", profile.display())]);
                self.log(line, LogTone::Accent);
                if self.backend().is_some() {
                    self.log_encoder_info();
                }
                ctx.request_repaint();
            }
            Action::SetQuality(q) => {
                // Choosing any quality tier (including the already-remembered
                // one) explicitly leaves target-size mode.
                let left_target = self.clear_target_size_mode();
                if self.quality == q && !left_target {
                    return;
                }
                self.quality = q;
                if left_target {
                    self.log_normal(tr(self.lang, "log_target_size_cleared"));
                }
                let label = tr(self.lang, q.label_key());
                let line = tf(self.lang, "log_quality_switched", &[("label", label)]);
                self.log(line, LogTone::Accent);
                self.log_encoder_info();
                ctx.request_repaint();
            }
            Action::SetResolution(r) => {
                if self.resolution == r {
                    return;
                }
                self.resolution = r;
                let label = tr(self.lang, r.label_key());
                let line = tf(self.lang, "log_resolution_switched", &[("label", label)]);
                self.log(line, LogTone::Accent);
                self.log_encoder_info();
            }
            Action::SetFileNameMode(mode) => {
                // Original is not actionable while any unfinished source lives
                // in the output folder. RandomSuffix is always available.
                if mode == FileNameMode::Original && self.original_file_name_blocked() {
                    return;
                }
                if self.file_name_mode == mode {
                    return;
                }
                self.file_name_mode = mode;
                if mode == FileNameMode::Custom && !self.custom_name_dirty {
                    self.custom_name = self.default_custom_name();
                }
                self.preview_dirty = true;
                let line = tf(self.lang, "log_filename_mode_switched", &[("mode", tr(self.lang, mode.label_key()))]);
                self.log(line, LogTone::Accent);
                ctx.request_repaint();
            }
            Action::StepConcurrency(delta) => {
                if self.is_busy() {
                    return;
                }
                let next = (self.concurrency + delta).clamp(1, 16);
                if next != self.concurrency {
                    self.concurrency = next;
                    // Concurrency is an app-wide preference, not part of a task
                    // snapshot, so it stays saved even while editing one.
                    let _ = self.persist_preference(settings::Preference::Concurrency(next));
                }
            }
            Action::RevealSource(id) => {
                if let Some(file) = self.queue.iter().find(|f| f.id == id) {
                    (self.reveal_result)(&file.path);
                }
            }
            Action::CopyPath(path) => {
                ctx.copy_text(path);
                self.copied_at = Some(Instant::now());
            }
            Action::StartUpdate => self.begin_update(ctx),
            Action::OpenTrim(id) => self.open_trim_dialog(id),
            Action::OpenSubtitles(id) => self.open_subtitle_dialog(id),
            Action::SetOutputContent(content) => self.set_output_content(content),
            Action::SetAudioFormat(format) => self.set_audio_format(format),
            Action::SetRemuxOnly(enabled) => self.set_remux_only(enabled),
            Action::SetLoudness(enabled) => self.set_loudness(enabled),
            Action::SetCopyVideoStream(enabled) => self.set_copy_video_stream(enabled),
            Action::ToggleAdvanced => self.advanced_open = !self.advanced_open,
            Action::CloseDialogCancel => self.close_dialog = false,
            Action::CloseDialogQuit => {
                self.close_dialog = false;
                self.flush_pending_preferences();
                if self.is_busy() {
                    self.exit_after_stop = true;
                    self.stop_batch(ctx);
                } else {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
            Action::SelectTaskKind(kind) => self.select_task_kind(kind),
            Action::EnqueueTask => self.enqueue_draft_task(),
            Action::BeginEditTask(id) => self.enter_task_edit(id),
            Action::UpdateTaskSnapshot => self.update_task_snapshot(),
            Action::CancelEdit => self.cancel_task_edit(),
            Action::DiscardEditConfirm => {
                self.discard_edit_dialog = false;
                self.finish_cancel_task_edit();
            }
            Action::DiscardEditKeep => self.discard_edit_dialog = false,
            Action::ToggleTaskChecked(id) => {
                if self.is_busy() {
                    return;
                }
                if let Some(task) = self.tasks.get(id) {
                    let next = !task.checked;
                    self.tasks.set_checked(id, next);
                }
            }
            Action::SetAllTasksChecked(checked) => {
                if self.is_busy() {
                    return;
                }
                let ids: Vec<u64> = self.tasks.tasks().iter().map(|t| t.id).collect();
                for id in ids {
                    self.tasks.set_checked(id, checked);
                }
            }
            Action::InvertTasksChecked => {
                if self.is_busy() {
                    return;
                }
                self.tasks.invert_checked();
            }
            Action::RemoveTask(id) => {
                if self.is_busy() {
                    self.set_status(self.t("task_locked_tip").into());
                    return;
                }
                if self.editing.as_ref().map(|e| e.task_id) == Some(id) {
                    self.set_status(self.t("task_locked_tip").into());
                    return;
                }
                self.tasks.remove(id);
                self.task_results.remove(&id);
                if self.task_error_open == Some(id) {
                    self.task_error_open = None;
                }
            }
            Action::ClearTasks => {
                if self.is_busy() {
                    self.set_status(self.t("task_locked_tip").into());
                    return;
                }
                if self.tasks.is_empty() {
                    return;
                }
                self.clear_tasks_dialog = true;
            }
            Action::MoveTask(id, to) => {
                if self.is_busy() {
                    return;
                }
                if self.tasks.move_task(id, to) {
                    self.task_focus = Some(id);
                }
            }
            Action::MoveDraftItem(id, to) => self.move_draft_item(id, to),
            Action::MoveTaskBy(id, delta) => {
                if self.is_busy() {
                    return;
                }
                if let Some(from) = self.tasks.index_of(id) {
                    let to = (from as i32 + delta).clamp(0, self.tasks.len().saturating_sub(1) as i32) as usize;
                    if to != from && self.tasks.move_task(id, to) {
                        self.task_focus = Some(id);
                        self.scroll_task_to = Some(id);
                    }
                }
            }
            Action::ToggleDraftCollapsed => {
                self.draft_collapsed = !self.draft_collapsed;
            }
            Action::ToggleTasksCollapsed => {
                self.tasks_collapsed = !self.tasks_collapsed;
            }
            Action::ToggleTaskError(id) => {
                self.task_files_open = None;
                if self.task_error_open == Some(id) {
                    self.task_error_open = None;
                    self.selected_failed_input = None;
                } else if let Some(first) = self.task_failed_file(id) {
                    self.task_error_open = Some(id);
                    self.selected_failed_input = Some(first.id);
                }
            }
            Action::ToggleTaskFiles(id) => {
                self.task_error_open = None;
                self.selected_failed_input = None;
                self.task_files_open = if self.task_files_open == Some(id) { None } else { Some(id) };
            }
            Action::SelectFailedInput(input_id) => {
                self.selected_failed_input = Some(input_id);
            }
            Action::RevealOutputPath(path) => {
                if Path::new(&path).is_file() {
                    (self.reveal_result)(&path);
                } else {
                    self.set_notice(NoticeKind::Warn, self.t("task_output_missing_title").into(), self.t("no_video_reveal").into());
                }
            }
            Action::RerunFailedAsNewTask(id) => self.rerun_failed_as_new_task(id),
            Action::ClearDraftSoftSubtitles => self.clear_draft_soft_subtitles(),
            Action::RevealTaskOutput(id) => {
                if let Some(final_path) = self.task_results.get(&id).and_then(|files| {
                    files.iter().find_map(|f| match &f.status {
                        RowStatus::Done { final_path } if !final_path.is_empty() => Some(final_path.clone()),
                        _ => None,
                    })
                }) {
                    (self.reveal_result)(&final_path);
                }
            }
            Action::TaskCardDoubleClicked(id) => self.open_task_output_folder(id),
            Action::ToggleTaskMenu => {
                self.task_menu_open = !self.task_menu_open;
                if self.task_menu_open {
                    let kind = self.now_params().kind();
                    self.task_menu_highlight = TaskKind::AVAILABLE.iter().position(|k| *k == kind).unwrap_or(0);
                    self.template_menu_open = false;
                }
            }
        }
    }
}

// ------------------------------------------------------------------ widgets

impl ConverterApp {
    fn button_colors(&self, kind: BtnKind, enabled: bool, hovered: bool, pressed: bool) -> (Color32, Color32, Stroke) {
        let p = &self.pal;
        if !enabled {
            return (p.raised, p.disabled, Stroke::new(1.0, p.line));
        }
        match kind {
            BtnKind::Primary => {
                let fill = if pressed { p.accent_pressed } else if hovered { p.accent_hover } else { p.accent };
                (fill, p.on_accent, Stroke::NONE)
            }
            BtnKind::Tonal => {
                let fill = if pressed { p.accent_tint } else if hovered { p.accent_tint_hi } else { p.accent_tint };
                let stroke = if hovered || pressed { p.accent } else { p.accent_border };
                (fill, p.accent_text, Stroke::new(1.0, stroke))
            }
            BtnKind::Secondary => {
                let fill = if pressed { p.pressed } else if hovered { p.raised_hover } else { p.raised };
                let stroke = if hovered || pressed { p.line_strong } else { p.line };
                (fill, p.text, Stroke::new(1.0, stroke))
            }
            BtnKind::Ghost => {
                let fill = if pressed { p.pressed } else if hovered { p.raised } else { Color32::TRANSPARENT };
                let stroke = if pressed { Stroke::new(1.0, p.line) } else { Stroke::NONE };
                (fill, if hovered { p.text } else { p.muted }, stroke)
            }
            BtnKind::Danger => {
                let fill = if pressed { p.danger_tint } else if hovered { icons::lerp_color(p.danger_tint, p.danger, 0.12) } else { p.danger_tint };
                let stroke = if hovered || pressed { p.danger } else { p.danger_border };
                (fill, p.danger, Stroke::new(1.0, stroke))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn button(
        &self,
        ui: &mut Ui,
        rect: Rect,
        id: Id,
        label: &str,
        icon: Option<Icon>,
        kind: BtnKind,
        enabled: bool,
        font: FontId,
        radius: u8,
    ) -> (Response, bool) {
        self.button_ex(ui, rect, id, label, icon, kind, enabled, font, radius, ButtonSemantic::Push)
    }

    /// Shared custom-painted button. `semantic` only describes the control to
    /// assistive technology; pointer, keyboard and command handling below stay
    /// one path for every flavour.
    #[allow(clippy::too_many_arguments)]
    fn button_ex(
        &self,
        ui: &mut Ui,
        rect: Rect,
        id: Id,
        label: &str,
        icon: Option<Icon>,
        kind: BtnKind,
        enabled: bool,
        font: FontId,
        radius: u8,
        semantic: ButtonSemantic,
    ) -> (Response, bool) {
        let p = &self.pal;
        // A parent `ui.disable()` used while a modal owns input must also silence
        // our custom-painted buttons (including their Enter/Space shortcut).
        let enabled = enabled && ui.is_enabled();
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let mut resp = ui.interact(rect, id, sense);
        match semantic {
            ButtonSemantic::Push => a11y::button(&resp, enabled, label),
            ButtonSemantic::Radio(selected) => a11y::radio(&resp, enabled, selected, label),
            ButtonSemantic::Disclosure(expanded) => a11y::disclosure(&resp, enabled, expanded, label),
        }
        if enabled {
            resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        }
        let hovered = enabled && resp.hovered();
        let pressed = enabled && resp.is_pointer_button_down_on();
        let key_click = enabled && resp.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space));
        let (fill, fg, stroke) = self.button_colors(kind, enabled, hovered, pressed);
        let painter = ui.painter();
        if fill != Color32::TRANSPARENT {
            painter.rect_filled(rect, CornerRadius::same(radius), fill);
        }
        if stroke != Stroke::NONE {
            painter.rect_stroke(rect, CornerRadius::same(radius), stroke, StrokeKind::Inside);
        }
        // Focus ring sits outside the control, in amber.
        if resp.has_focus() && enabled {
            let ring = rect.expand(2.0);
            painter.rect_stroke(ring, CornerRadius::same(radius + 2), Stroke::new(1.5, p.accent), StrokeKind::Inside);
        }
        let icon_px = 15.0;
        let gap = 7.0;
        let icon_w = if icon.is_some() { icon_px + gap } else { 0.0 };
        let shown_label = self.elide(&painter, label, &font, button_text_budget(rect.width(), icon.is_some()));
        let text_w = painter.layout_no_wrap(shown_label.clone(), font.clone(), fg).size().x;
        let total_w = text_w + icon_w;
        let start_x = rect.center().x - total_w / 2.0;
        if let Some(ic) = icon {
            let ir = Rect::from_min_size(pos2(start_x, rect.center().y - icon_px / 2.0), Vec2::splat(icon_px));
            ic.paint(painter, ir, fg, 1.7, fill);
        }
        let tx = start_x + icon_w;
        painter.text(pos2(tx, rect.center().y), Align2::LEFT_CENTER, shown_label, font, fg);
        let at_action = match semantic {
            ButtonSemantic::Disclosure(expanded) => a11y::disclosure_action(ui, &resp, enabled, expanded),
            _ => false,
        };
        let clicked = enabled && (resp.clicked() || key_click || at_action);
        (resp, clicked)
    }

    fn measure_button(&self, ui: &Ui, label: &str, icon: Option<Icon>, font: FontId, pad_x: f32) -> f32 {
        let tw = ui.painter().layout_no_wrap(label.to_string(), font, Color32::WHITE).size().x;
        tw + if icon.is_some() { 15.0 + 7.0 } else { 0.0 } + pad_x * 2.0
    }

    fn elide(&self, p: &egui::Painter, text: &str, font: &FontId, max_w: f32) -> String {
        if max_w <= 0.0 {
            return String::new();
        }
        let full = p.layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE);
        if full.size().x <= max_w {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        let mut lo = 0usize;
        let mut hi = chars.len();
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            let candidate: String = chars[..mid].iter().collect::<String>() + "…";
            let w = p.layout_no_wrap(candidate, font.clone(), Color32::WHITE).size().x;
            if w <= max_w {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        if lo == 0 {
            "…".to_string()
        } else {
            chars[..lo].iter().collect::<String>() + "…"
        }
    }

    fn elide_middle(&self, p: &egui::Painter, text: &str, font: &FontId, max_w: f32) -> String {
        if max_w <= 0.0 {
            return String::new();
        }
        let full = p.layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE);
        if full.size().x <= max_w {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        // Keep more of the tail than the head: folder names live at the end.
        for keep_total in (2..chars.len()).rev() {
            let head = keep_total / 3;
            let tail = keep_total - head;
            let candidate: String = chars[..head].iter().collect::<String>() + "…" + &chars[chars.len() - tail..].iter().collect::<String>();
            let w = p.layout_no_wrap(candidate.clone(), font.clone(), Color32::WHITE).size().x;
            if w <= max_w {
                return candidate;
            }
        }
        "…".to_string()
    }
}
// ------------------------------------------------------------------ frame

impl ConverterApp {
    pub fn update_ui(&mut self, ui: &mut Ui, ctx: &egui::Context, gl: Option<&eframe::glow::Context>) {
        let now = ctx.input(|i| i.time);
        let dt = ((now - self.last_frame) as f32).clamp(0.0, 0.25);
        self.last_frame = now;
        self.frame_dt = dt;
        // Commit any pending magnification geometry hand-off first. Only a
        // settled window reports its normal inner size; transient frames while
        // egui zoom and the native resize cross over must not be remembered.
        self.commit_ui_scale(ctx);
        if self.scale_resize.is_none() {
            // Track the main window's normal inner size before handling a
            // possible close later in this frame, so no resize is lost.
            self.observe_window_size(ctx);
        }
        // First native frame only: center the restored/default-size window.
        self.center_window_once(ctx);
        self.seg_anim.begin_frame();
        // Removed tasks must not leave a half-finished animation behind that
        // would keep the frame clock awake forever.
        let live_tasks: HashSet<u64> = self.tasks.tasks().iter().map(|t| t.id).collect();
        self.task_check_anim.retain(|id, _| live_tasks.contains(id));
        self.error_reveal.retain(|id, _| live_tasks.contains(id));

        // Closing the floating log window is local to that window: remember
        // that it is hidden, keep every entry, and keep the main batch running.
        let log_id = log_viewport_id();
        if self.log_window_open {
            let log_close_requested = ctx.input(|i| {
                i.raw.viewports.get(&log_id).map(|v| v.close_requested()).unwrap_or(false)
            });
            if log_close_requested {
                self.log_window_open = false;
                self.log_focus_pending = false;
                self.log_native_theme = None;
                self.copied_at = None;
            }
        }

        // The theme command sent while the window was being created can be lost;
        // once the event loop is running, re-apply the saved theme so a saved
        // light theme also gets a light native title bar on launch, not only
        // after a manual toggle.
        if let Some(at) = self.theme_sync_at {
            let settle = Duration::from_millis(260);
            if at.elapsed() >= settle {
                self.theme_sync_at = None;
                ctx.send_viewport_cmd(ViewportCommand::SetTheme(match self.theme {
                    ThemeKind::Dark => egui::SystemTheme::Dark,
                    ThemeKind::Light => egui::SystemTheme::Light,
                }));
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(settle - at.elapsed());
            }
        }

        // Native close button: unfinished work lives in encoder memory, paused
        // or not. Closing must explicitly stop and discard it, never silently
        // orphan frozen FFmpeg children or claim the progress was saved.
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested {
            if self.update_phase == UpdatePhase::Restarting {
                // The replacement has already been launched; let this process go.
                self.flush_pending_preferences();
            } else if self.is_busy() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                if self.close_dialog {
                    self.apply_action(Action::CloseDialogQuit, ctx);
                } else {
                    self.close_dialog = true;
                }
            } else if self.is_updating() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.set_notice(NoticeKind::Info, self.t("update_running_title").into(), self.t("update_running_msg").into());
            } else {
                self.flush_pending_preferences();
            }
        }

        self.poll_probe(ctx);
        self.poll_estimate(ctx);
        self.poll_worker(ctx);
        self.poll_update(ctx);
        self.poll_extraction(ctx);
        self.poll_shell_open(ctx);

        // ---- animation clocks (all ease-out, snap when within a pixel).
        let cs = self.now_params().control_state();
        self.control_anim.approach(&cs, dt);
        let transport_target = if self.lifecycle == Lifecycle::Stopped { 0.0 } else { 1.0 };
        self.transport_anim += (transport_target - self.transport_anim) * (1.0 - (-dt * 11.0).exp());
        if (transport_target - self.transport_anim).abs() < 0.002 {
            self.transport_anim = transport_target;
        }
        let now_instant = Instant::now();
        if let Some((_, at)) = self.task_enter {
            if at.elapsed() > Duration::from_millis(320) {
                self.task_enter = None;
            }
        }
        if let Some((_, at)) = self.task_flash {
            if at.elapsed() > Duration::from_millis(700) {
                self.task_flash = None;
            }
        }
        let shake_window = Duration::from_secs_f32(ERROR_SHAKE_SECS + 0.06);
        self.task_alerts.retain(|_, at| at.elapsed() < shake_window);

        // Smooth the per-file progress so bars glide between ffmpeg reports.
        if let Some(batch) = &mut self.batch {
            // Frozen rows stay exactly where they were; smoothing resumes
            // from that position only after the user clicks Resume.
            if batch.phase != BatchPhase::Paused {
                for i in 0..batch.displayed.len() {
                    let target = batch.fractions[i].clamp(0.0, 1.0);
                    let cur = batch.displayed[i];
                    let k = if target >= 1.0 { 1.0 - (-dt * 14.0).exp() } else { 1.0 - (-dt * 7.0).exp() };
                    batch.displayed[i] = cur + (target - cur) * k as f64;
                }
            }
        }
        if let Some(t) = self.output_dirty_at {
            if t.elapsed() > Duration::from_millis(550) {
                self.flush_output_dir_preference();
            }
        }
        self.poll_window_size(ctx);
        if let Some(t) = self.copied_at {
            if t.elapsed() > Duration::from_millis(1600) {
                self.copied_at = None;
            }
        }

        // A background update *check* is not a modal: it must never dim or
        // disable the workspace. Only an active download/install owns input.
        let had_overlay = self.trim_dialog.is_some()
            || self.subtitle_dialog.is_some()
            || self.close_dialog
            || self.discard_edit_dialog
            || self.confirm_rerun_dialog
            || self.clear_tasks_dialog
            || self.settings_dialog
            || self.is_updating();

        // Files dropped onto the window. OS drop events bypass widget hit-testing,
        // so ignore them explicitly while a dialog owns the window: a modal must
        // not silently add or remove queue entries behind the user's dialog.
        let dropped: Vec<String> = ctx.input(|i| {
            i.raw.dropped_files.iter().map(|f| f.path().to_string_lossy().into_owned()).collect()
        });
        if !dropped.is_empty() {
            if self.subtitle_dialog.is_some() && self.trim_dialog.is_none() && !self.close_dialog && !self.is_updating() {
                // OS drops bypass egui hit-testing, so the open subtitle panel
                // claims them explicitly: every supported subtitle file in
                // the drop is offered together instead of being discarded as
                // a background dialog drop.
                if let Some(mut dlg) = self.subtitle_dialog.take() {
                    self.add_subtitle_files_to_dialog(&mut dlg, dropped, ctx);
                    self.subtitle_dialog = Some(dlg);
                }
            } else if !had_overlay {
                self.handle_drop(dropped);
            }
        }
        let drop_hover = !had_overlay && ctx.input(|i| !i.raw.hovered_files.is_empty());
        let subtitle_drop_hover = self.subtitle_dialog.is_some()
            && self.trim_dialog.is_none()
            && ctx.input(|i| !i.raw.hovered_files.is_empty());
        if drop_hover || subtitle_drop_hover {
            ctx.set_cursor_icon(CursorIcon::Copy);
        }

        self.refresh_preview();

        let pal = self.pal.clone();
        let full = ui.max_rect();
        let painter = ui.painter().clone();
        painter.rect_filled(full, CornerRadius::ZERO, pal.bg);

        let header = Rect::from_min_max(full.min, pos2(full.max.x, full.min.y + HEADER_H));
        let footer = Rect::from_min_max(pos2(full.min.x, full.max.y - FOOTER_H), full.max);
        let body = Rect::from_min_max(pos2(full.min.x, header.bottom()), pos2(full.max.x, footer.top()));
        let sidebar_w = SIDEBAR_W.min((body.width() * 0.42).max(300.0));
        let sidebar = Rect::from_min_max(pos2(body.right() - sidebar_w, body.top()), body.max);
        let queue = Rect::from_min_max(body.min, pos2(body.right() - sidebar_w, body.bottom()));

        if had_overlay {
            // Dialog owns focus while open: drop any old keyboard focus on the
            // queue/settings before drawing the disabled main surface.
            ctx.memory_mut(|m| m.stop_text_input());
        }
        let mut actions: Vec<Action> = Vec::new();
        // One disabled child scope for the whole main surface. Custom-painted
        // widgets still allocate/draw, but no button, row, checkbox or slider
        // underneath can become hovered/clicked while a dialog is open.
        let blank_clicked = ui
            .scope(|ui| {
                if had_overlay {
                    ui.disable();
                }
                // Registered before every real control so it only wins hit-testing on
                // inert canvas space. Clicking controls, rows, scrollbar handles keeps
                // selection; clicking genuine blank space dismisses it.
                // Inert canvas hit area only: never a keyboard tab stop and
                // never an accessibility control.
                let blank_click = ui.interact(full, Id::new("canvas_blank_dismiss"), Sense::CLICK);
                self.draw_header(ui, ctx, header, &mut actions);
                self.draw_sidebar(ui, ctx, sidebar, &mut actions);
                self.draw_queue(ui, ctx, queue, drop_hover, now as f32, &mut actions);
                self.draw_footer(ui, ctx, footer, &mut actions);
                if drop_hover {
                    self.draw_drop_overlay(&painter, full, now as f32);
                }
                blank_click.clicked()
            })
            .inner;
        if self.close_dialog {
            self.draw_close_dialog(ctx);
        }
        if self.discard_edit_dialog {
            self.draw_discard_edit_dialog(ctx);
        }
        if self.confirm_rerun_dialog {
            self.draw_confirm_rerun_dialog(ctx);
        }
        if self.clear_tasks_dialog {
            self.draw_clear_tasks_dialog(ctx);
        }
        if self.settings_dialog {
            self.draw_settings_dialog(ctx);
        }
        self.draw_update_dialogs(ctx);
        self.draw_p0_dialogs(ui, ctx, gl);

        let had_actions = !actions.is_empty();
        for action in actions {
            self.apply_action(action, ctx);
        }
        if blank_clicked && !had_overlay && !self.selected.is_empty() {
            self.selected.clear();
            self.anchor_idx = None;
            self.focus_idx = None;
            ctx.request_repaint();
        }

        // The log lives in its own native viewport/window. It is rendered
        // immediately here (sharing `self` with the main UI without cloning or
        // locking the log), can take keyboard focus on its own, and simply
        // stops being shown when its X is clicked. The main window is never
        // resized or crowded by it.
        if self.log_window_open {
            let builder = egui::ViewportBuilder::default()
                .with_title(self.t("log_window_title"))
                .with_inner_size(LOG_WINDOW_SIZE)
                .with_min_inner_size(LOG_WINDOW_MIN_SIZE)
                .with_resizable(true)
                .with_active(true);
            let mut log_actions: Vec<Action> = Vec::new();
            ctx.show_viewport_immediate(log_id, builder, |ui, _class| {
                self.draw_log_window(ui, &mut log_actions);
            });
            if self.log_focus_pending {
                self.log_focus_pending = false;
                ctx.send_viewport_cmd_to(log_id, ViewportCommand::Focus);
                ctx.request_repaint();
            }
            if !log_actions.is_empty() {
                for action in log_actions {
                    self.apply_action(action, ctx);
                }
                ctx.request_repaint();
            }
        }

        // Keep the clock moving for the states that animate, and keep polling
        // worker events while stopping. While paused nothing animates; a slow
        // poll still picks up a file that finished naturally just before the
        // freeze so its Completed transition cannot wait for mouse movement.
        let batch_phase = self.batch.as_ref().map(|b| (b.phase, b.stopping));
        let animating = matches!(batch_phase, Some((BatchPhase::Running, _)) | Some((BatchPhase::Paused, true)))
            || self.lifecycle == Lifecycle::Running;
        let poll_paused = matches!(batch_phase, Some((BatchPhase::Paused, false)));
        let anims_running = !self.control_anim.settled(&cs)
            || (transport_target - self.transport_anim).abs() > 0.002
            || self.task_enter.is_some()
            || self.task_flash.is_some()
            || self.seg_anim.any_moving()
            || self.task_check_anim.values().any(|v| *v > 0.002 && *v < 0.998)
            || self.error_reveal.values().any(|v| *v > 0.002 && *v < 0.998)
            || !self.task_alerts.is_empty()
            || had_actions;
        // Idle surfaces stay static: the Add Files button no longer pulses, so
        // nothing here schedules repaints just because the draft is empty.
        let needs_clock = animating
            || anims_running
            || self.current_codec_probing()
            || self.close_dialog
            || self.discard_edit_dialog
            || self.confirm_rerun_dialog
            || self.clear_tasks_dialog
            || self.update_needs_poll()
            || self.trim_dialog.is_some()
            || self.extraction_rx.is_some()
            || self.lifecycle == Lifecycle::Running;
        let _ = now_instant;
        if needs_clock {
            // Animate on the display's own cadence. A 50 ms timer capped the
            // ruler, sweep and every thumb at ~20 fps, which read as judder
            // even though egui's renderer was already painting on the GPU.
            // VSync-paced frames keep the same clocks smooth; paused/static
            // states below still sleep instead of spinning.
            ctx.request_repaint();
        } else if poll_paused {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if self.copied_at.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
        if let Some(t) = self.output_dirty_at {
            let remain = Duration::from_millis(550).saturating_sub(t.elapsed());
            ctx.request_repaint_after(remain.max(Duration::from_millis(30)));
        }
    }

    fn draw_header(&mut self, ui: &mut Ui, _ctx: &egui::Context, rect: Rect, actions: &mut Vec<Action>) {
        let p = self.pal.clone();
        let lang = self.lang;
        let painter = ui.painter().clone();
        painter.rect_filled(rect, CornerRadius::ZERO, p.bar);
        painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.line));
        // A thin amber glint along the very top, like light catching a panel edge.
        painter.hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, with_alpha(p.accent, if p.dark { 0.10 } else { 0.0 })));

        let cy = rect.center().y;
        let logo_size = 34.0;
        let logo_rect = Rect::from_min_size(pos2(rect.left() + PAD_X, cy - logo_size / 2.0), Vec2::splat(logo_size));
        icons::logo(&painter, logo_rect, &p);

        let wx = logo_rect.right() + 13.0;
        let word_font = theme::font_display(theme::scale::DISPLAY);
        let r1 = painter.text(pos2(wx, cy - 7.0), Align2::LEFT_CENTER, "Anque", word_font.clone(), p.accent_text);
        let r2 = painter.text(pos2(r1.right(), cy - 7.0), Align2::LEFT_CENTER, " Video Converter", word_font, p.text);
        painter.text(pos2(wx + 1.0, cy + 11.5), Align2::LEFT_CENTER, tr(lang, "tagline"), theme::font(theme::scale::CAPTION), p.muted);
        self.draw_header_update(ui, &painter, r2.right(), cy - 7.0, actions);

        let mut x = rect.right() - PAD_X;

        // Theme toggle.
        let theme_rect = Rect::from_center_size(pos2(x - 17.0, cy), Vec2::splat(34.0));
        x -= 34.0 + 8.0;
        let (resp, clicked) = self.button(ui, theme_rect, Id::new("btn_theme"), "", None, BtnKind::Ghost, true, theme::font(theme::scale::COMPACT), 9);
        // Icon-only on screen; give assistive technology the localized action.
        a11y::button(&resp, ui.is_enabled(), tr(lang, "tip_theme"));
        let hovered = resp.hovered();
        let glyph_bg = if hovered { p.raised } else { p.bar };
        let glyph_col = if hovered { p.accent_text } else { p.muted };
        let glyph_rect = Rect::from_center_size(theme_rect.center(), Vec2::splat(17.0));
        if self.theme == ThemeKind::Dark {
            icons::sun(&painter, glyph_rect, glyph_col, 1.6);
        } else {
            icons::moon(&painter, glyph_rect, glyph_col, 1.6, glyph_bg);
        }
        let _ = resp.on_hover_text(tr(lang, "tip_theme"));
        if clicked {
            actions.push(Action::ToggleTheme);
        }

        // Language segmented pill: 中 | 日 | EN.
        let seg_w = [34.0f32, 34.0, 38.0];
        let pill_w: f32 = seg_w.iter().sum::<f32>() + 6.0;
        let pill_rect = Rect::from_center_size(pos2(x - pill_w / 2.0, cy), vec2(pill_w, 32.0));
        x -= pill_w + 8.0;
        painter.rect_filled(pill_rect, CornerRadius::same(9), p.raised);
        painter.rect_stroke(pill_rect, CornerRadius::same(9), Stroke::new(1.0, p.line), StrokeKind::Inside);
        let langs = [(Lang::Zh, "中"), (Lang::Ja, "日"), (Lang::En, "EN")];
        let lang_offsets = [0.0f32, 34.0, 68.0];
        let active_lang = langs.iter().position(|(l, _)| *l == lang).unwrap_or(0);
        self.seg_anim.language.approach(
            [3.0 + lang_offsets[active_lang], 3.0, seg_w[active_lang], 26.0],
            self.frame_dt,
        );
        let lang_thumb = self.seg_anim.language.rect_in(pill_rect);
        painter.rect_filled(lang_thumb, CornerRadius::same(6), p.accent_tint);
        painter.rect_stroke(lang_thumb, CornerRadius::same(6), Stroke::new(1.0, p.accent_border), StrokeKind::Inside);
        for (((l, label), sw), off) in langs.iter().zip(seg_w.iter()).zip(lang_offsets) {
            let cell = Rect::from_min_size(pos2(pill_rect.left() + 3.0 + off, pill_rect.top() + 3.0), vec2(*sw, 26.0));
            let active = *l == lang;
            let r = ui.interact(cell, Id::new(("lang_seg", l.key())), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            // Language options are spoken by their autonym, not just the
            // two-letter painted badge, and report the active selection.
            a11y::radio(&r, ui.is_enabled(), active, l.autonym());
            let key_click = r.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space));
            if active {
                painter.text(cell.center(), Align2::CENTER_CENTER, *label, theme::font(theme::scale::COMPACT), p.accent_text);
            } else {
                // Keep hover feedback underneath the travelling thumb so the
                // just-deselected cell never paints over it mid-transition.
                if r.hovered() && !lang_thumb.intersects(cell) {
                    painter.rect_filled(cell, CornerRadius::same(6), p.raised_hover);
                }
                let col = if r.hovered() { p.text } else { p.muted };
                painter.text(cell.center(), Align2::CENTER_CENTER, *label, theme::font(theme::scale::COMPACT), col);
            }
            if r.has_focus() {
                painter.rect_stroke(cell.expand(1.0), CornerRadius::same(7), Stroke::new(1.5, p.accent), StrokeKind::Inside);
            }
            let r = r.on_hover_text(tr(lang, "tip_language"));
            if r.clicked() || key_click {
                actions.push(Action::SetLang(*l));
            }
        }

        // Settings button. Same tonal pill as Show log, placed immediately to
        // its right (the header is laid out from the right edge inward, so it
        // is drawn before the log button). Active/open uses the same accent
        // tint as an open log window.
        let settings_open = self.settings_dialog;
        let settings_label = tr(lang, "settings_title");
        let settings_font = theme::font(theme::scale::COMPACT);
        let sw = self.measure_button(ui, settings_label, Some(Icon::Gear), settings_font.clone(), 11.0);
        let settings_rect = Rect::from_center_size(pos2(x - sw / 2.0, cy), vec2(sw, 32.0));
        x -= sw + 8.0;
        let sr = ui
            .interact(settings_rect, Id::new("btn_settings"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        a11y::button(&sr, ui.is_enabled(), settings_label);
        let skey = sr.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space));
        let shov = sr.hovered();
        let (sfill, sstroke, sfg) = if settings_open {
            (p.accent_tint, Stroke::new(1.0, p.accent_border), p.accent_text)
        } else if shov {
            (p.raised_hover, Stroke::new(1.0, p.line_strong), p.text)
        } else {
            (p.raised, Stroke::new(1.0, p.line), p.muted)
        };
        painter.rect_filled(settings_rect, CornerRadius::same(9), sfill);
        painter.rect_stroke(settings_rect, CornerRadius::same(9), sstroke, StrokeKind::Inside);
        if sr.has_focus() {
            painter.rect_stroke(settings_rect.expand(2.0), CornerRadius::same(11), Stroke::new(1.5, p.accent), StrokeKind::Inside);
        }
        let stw = painter.layout_no_wrap(settings_label.to_string(), settings_font.clone(), sfg).size().x;
        let total_w = 15.0 + 7.0 + stw;
        let start_x = settings_rect.center().x - total_w / 2.0;
        icons::gear(
            &painter,
            Rect::from_min_size(pos2(start_x, settings_rect.center().y - 7.5), Vec2::splat(15.0)),
            sfg,
            1.55,
        );
        painter.text(pos2(start_x + 22.0, settings_rect.center().y), Align2::LEFT_CENTER, settings_label, settings_font, sfg);
        let sr = sr.on_hover_text(tr(lang, "tip_settings"));
        if sr.clicked() || skey {
            actions.push(Action::ShowSettings);
        }

        // Log window button. It always opens or raises the separate native log
        // window; closing that window (or its X) never discards the history.
        let log_open = self.log_window_open;
        let log_label = tr(lang, "show_log");
        let log_font = theme::font(theme::scale::COMPACT);
        let lw = self.measure_button(ui, log_label, Some(Icon::List), log_font.clone(), 11.0);
        let log_rect = Rect::from_center_size(pos2(x - lw / 2.0, cy), vec2(lw, 32.0));
        let lr = ui.interact(log_rect, Id::new("btn_log"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        a11y::button(&lr, ui.is_enabled(), log_label);
        let lkey = lr.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space));
        let lhov = lr.hovered();
        let (lfill, lstroke, lfg) = if log_open {
            (p.accent_tint, Stroke::new(1.0, p.accent_border), p.accent_text)
        } else if lhov {
            (p.raised_hover, Stroke::new(1.0, p.line_strong), p.text)
        } else {
            (p.raised, Stroke::new(1.0, p.line), p.muted)
        };
        painter.rect_filled(log_rect, CornerRadius::same(9), lfill);
        painter.rect_stroke(log_rect, CornerRadius::same(9), lstroke, StrokeKind::Inside);
        if lr.has_focus() {
            painter.rect_stroke(log_rect.expand(2.0), CornerRadius::same(11), Stroke::new(1.5, p.accent), StrokeKind::Inside);
        }
        let ltw = painter.layout_no_wrap(log_label.to_string(), log_font.clone(), lfg).size().x;
        let total_w = 15.0 + 7.0 + ltw;
        let start_x = log_rect.center().x - total_w / 2.0;
        icons::list(&painter, Rect::from_min_size(pos2(start_x, log_rect.center().y - 7.5), Vec2::splat(15.0)), lfg, 1.6);
        painter.text(pos2(start_x + 22.0, log_rect.center().y), Align2::LEFT_CENTER, log_label, log_font, lfg);
        if self.has_errors && !log_open {
            painter.circle_filled(pos2(log_rect.right() - 7.0, log_rect.top() + 7.0), 3.4, p.danger);
        }
        let lr = lr.on_hover_text(tr(lang, if log_open { "log_window_focus_tip" } else { "show_log" }));
        if lr.clicked() || lkey {
            actions.push(Action::ShowLog);
        }
    }

    fn draw_drop_overlay(&self, painter: &egui::Painter, full: Rect, t: f32) {
        let p = &self.pal;
        let scrim = if p.dark {
            Color32::from_rgba_unmultiplied(10, 7, 6, 200)
        } else {
            Color32::from_rgba_unmultiplied(247, 243, 236, 220)
        };
        painter.rect_filled(full, CornerRadius::ZERO, scrim);
        let plate = full.shrink(16.0);
        draw_dashed_round_rect(painter, plate, 20.0, 11.0, 7.0, Stroke::new(2.0, p.accent));
        let c = full.center();
        let logo_rect = Rect::from_center_size(pos2(c.x, c.y - 66.0), Vec2::splat(54.0));
        // A gentle breathing of the drop ring: draw the mark and copy.
        let pulse = 0.75 + 0.25 * (t * 3.0).sin();
        painter.circle_filled(pos2(c.x, c.y - 14.0), 70.0, with_alpha(p.accent, 0.06 * pulse));
        icons::logo(painter, logo_rect, p);
        painter.text(pos2(c.x, c.y + 14.0), Align2::CENTER_CENTER, tr(self.lang, "drop_overlay_title"), theme::font_display(theme::scale::DISPLAY), p.text);
        painter.text(pos2(c.x, c.y + 44.0), Align2::CENTER_CENTER, tr(self.lang, "drop_overlay_sub"), theme::font(theme::scale::BODY), p.muted);
    }

    fn draw_footer(&mut self, ui: &mut Ui, ctx: &egui::Context, rect: Rect, actions: &mut Vec<Action>) {
        let p = self.pal.clone();
        let lang = self.lang;
        let painter = ui.painter().clone();
        painter.rect_filled(rect, CornerRadius::ZERO, p.footer);
        painter.hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, p.line));
        let status_h = STATUS_BAR_H;
        let controls = Rect::from_min_max(rect.min, pos2(rect.max.x, rect.bottom() - status_h));
        let status_rect = Rect::from_min_max(pos2(rect.left(), controls.bottom()), rect.max);
        let top = controls.top();
        let cy = controls.center().y;
        let x0 = rect.left() + PAD_X;
        let right = rect.right() - PAD_X;

        // Quiet shortcut: open the output folder.
        let out_rect = Rect::from_center_size(pos2(right - 18.0, cy), Vec2::splat(36.0));
        let (oresp, oclicked) = self.button(ui, out_rect, Id::new("btn_open_output"), "", None, BtnKind::Ghost, true, theme::font(theme::scale::COMPACT), 9);
        // Icon-only on screen; keep its action named in every language.
        a11y::button(&oresp, ui.is_enabled(), tr(lang, "menu_open_output"));
        let ohover = oresp.hovered();
        icons::output_folder(&painter, Rect::from_center_size(out_rect.center(), Vec2::splat(17.0)), if ohover { p.accent_text } else { p.muted }, 1.6);
        let _ = oresp.on_hover_text(tr(lang, "menu_open_output"));
        if oclicked {
            actions.push(Action::OpenOutputFolder);
        }
        let right_limit = out_rect.left() - 16.0;

        // Transport cluster: one bright amber button that morphs between Start
        // (204 px), Pause/Resume (half width) and a coral Stop that slides out.
        let t = self.transport_anim.clamp(0.0, 1.0);
        let btn_w = 204.0 + (102.0 - 204.0) * t;
        let btn_h = 48.0f32;
        let btn_rect = Rect::from_center_size(pos2(x0 + btn_w / 2.0, cy), vec2(btn_w, btn_h));
        let btn_font = theme::font(theme::scale::HEADING);
        let mut cluster_right = btn_rect.right();
        let stopping = self.batch.as_ref().map(|b| b.stopping).unwrap_or(false);
        match self.lifecycle {
            Lifecycle::Stopped => {
                let can_start = self.transport_start_enabled();
                let (_, clicked) = self.button(ui, btn_rect, Id::new("btn_transport"), tr(lang, "btn_start"), Some(Icon::Play), BtnKind::Primary, can_start, btn_font, 12);
                if clicked {
                    actions.push(Action::Start);
                }
            }
            Lifecycle::Running => {
                if stopping {
                    let (_, _) = self.button(ui, btn_rect, Id::new("btn_transport"), tr(lang, "stopping"), Some(Icon::Stop), BtnKind::Primary, false, btn_font, 12);
                } else {
                    let (_, clicked) = self.button(ui, btn_rect, Id::new("btn_transport"), tr(lang, "btn_pause"), Some(Icon::Pause), BtnKind::Primary, true, btn_font, 12);
                    if clicked {
                        actions.push(Action::Pause);
                    }
                }
            }
            Lifecycle::Paused => {
                let (_, clicked) = self.button(ui, btn_rect, Id::new("btn_transport"), tr(lang, "btn_resume"), Some(Icon::Play), BtnKind::Primary, true, btn_font, 12);
                if clicked {
                    actions.push(Action::Resume);
                }
            }
        }
        if self.lifecycle != Lifecycle::Stopped && t > 0.02 {
            let stop_w = 124.0 * t.clamp(0.0, 1.0);
            let stop_rect = Rect::from_center_size(pos2(btn_rect.right() + 8.0 * t + stop_w / 2.0, cy), vec2(stop_w.max(1.0), btn_h));
            if stop_w > 30.0 {
                let label = if stopping { tr(lang, "stopping") } else { tr(lang, "stop_conversion") };
                let (_, clicked) = self.button(ui, stop_rect, Id::new("btn_stop_secondary"), label, Some(Icon::Stop), BtnKind::Danger, !stopping, theme::font(theme::scale::HEADING), 12);
                if clicked {
                    actions.push(Action::Stop);
                }
            }
            cluster_right = stop_rect.right();
        }

        let mid_left = cluster_right + 22.0;
        let show_readout = self.batch.is_some() || self.completion.is_some();
        let readout_w = 156.0f32;
        let (mid_right, readout_rect) = if show_readout {
            let rr = Rect::from_min_max(pos2(right_limit - readout_w, top + 8.0), pos2(right_limit, controls.bottom() - 6.0));
            let mr = rr.left() - 14.0;
            painter.vline(rr.left() - 7.0, egui::Rangef::new(top + 14.0, controls.bottom() - 14.0), Stroke::new(1.0, p.line));
            (mr, Some(rr))
        } else {
            (right_limit, None)
        };
        let mid_w = (mid_right - mid_left).max(10.0);

        if let Some(batch) = &self.batch {
            let finished_here = batch.finished;
            let phase = batch.phase;
            let paused = phase == BatchPhase::Paused && !batch.stopping;
            let task_no = self.run_info.as_ref().map(|i| i.finished_tasks + 1).unwrap_or(1);
            let remaining = self
                .tasks
                .tasks()
                .iter()
                .filter(|t| t.checked && !matches!(t.state, TaskState::Running | TaskState::Completed { .. }))
                .count();
            let total_tasks = task_no + (remaining + 1).saturating_sub(1);
            let task = self.tasks.get(batch.task_id);
            let task_name = task.map(|task| Self::task_display_name(task, lang)).unwrap_or_default();
            let title = if batch.stopping {
                tr(lang, "stopping").to_string()
            } else if paused {
                tr(lang, "paused").to_string()
            } else {
                tf(
                    lang,
                    "task_progress_title",
                    &[
                        ("task", &task_no.to_string()),
                        ("tasks", &total_tasks.to_string()),
                        ("name", &task_name),
                        ("done", &finished_here.to_string()),
                        ("total", &batch.total.to_string()),
                    ],
                )
            };
            let title_font = theme::font_semibold(theme::scale::BODY);
            let content_right = readout_rect.map(|rr| rr.left() - 12.0).unwrap_or(mid_right);
            let span_w = (content_right - mid_left).max(40.0);
            let title_shown = self.elide(&painter, &title, &title_font, span_w * 0.62);
            let title_right = mid_left + painter.layout_no_wrap(title_shown.clone(), title_font.clone(), Color32::WHITE).size().x;
            let mid_painter = painter.with_clip_rect(Rect::from_min_max(
                pos2(mid_left - 4.0, top),
                pos2(content_right + 4.0, controls.bottom()),
            ));
            mid_painter.text(pos2(mid_left, top + 25.0), Align2::LEFT_CENTER, &title_shown, title_font, p.text);
            let detail = if batch.copy_video_stream {
                format!(
                    "{} · {} · {} {}",
                    tr(lang, "copy_video_short"),
                    batch.template.container.display(),
                    tr(lang, "footer_audio_format"),
                    batch.audio_format.display()
                )
            } else if batch.remux_only {
                format!("{} · {}", tr(lang, "remux_log_label"), batch.template.label())
            } else if batch.output_content == OutputContent::AudioOnly {
                format!("{} · {}", tr(lang, "content_audio_only"), batch.audio_format.display())
            } else {
                let backend = backend_by_key(batch.backend_key);
                let grade = if batch.template.video == VideoCodec::ProRes {
                    batch.prores_profile.display().to_string()
                } else if let Some(size) = batch.target_size_mib {
                    tf(lang, "task_sum_target", &[("size", &size.to_string())])
                } else {
                    tr(lang, batch.quality.label_key()).to_string()
                };
                let mode = match batch.output_content {
                    OutputContent::FullVideo => String::new(),
                    OutputContent::VideoOnly => format!(" · {}", tr(lang, "content_video_only")),
                    OutputContent::Separate => format!(" · {}", tr(lang, "content_separate")),
                    OutputContent::AudioOnly => String::new(),
                };
                format!(
                    "{} · {}{} · {} · {}",
                    backend.map(|b| b.label).unwrap_or("?"),
                    batch.template.label(),
                    mode,
                    grade,
                    tr(lang, batch.resolution.label_key())
                )
            };
            let detail_font = theme::font(theme::scale::CAPTION);
            let detail = self.elide(&painter, &detail, &detail_font, (content_right - title_right - 16.0).max(0.0));
            mid_painter.text(pos2(content_right, top + 25.0), Align2::RIGHT_CENTER, detail, detail_font, p.faint);

            let work_total = batch.total.saturating_sub(batch.failed).max(1) as f64;
            let work_done: f64 = batch
                .displayed
                .iter()
                .enumerate()
                .filter(|(i, _)| {
                    let failed = batch
                        .item_ids
                        .get(*i)
                        .and_then(|id| self.find_item(*id))
                        .map(|f| matches!(f.status, RowStatus::Failed { .. }))
                        .unwrap_or(false);
                    !failed
                })
                .map(|(_, v)| *v)
                .sum();
            let frac = (work_done / work_total).clamp(0.0, 1.0) as f32;
            let fill_col = if paused { p.muted } else { p.accent };
            self.draw_ruler(&mid_painter, Rect::from_min_size(pos2(mid_left, top + 44.0), vec2(span_w, 9.0)), frac, fill_col, false, paused, &p);

            if let Some(rr) = readout_rect {
                let elapsed = batch.active_elapsed();
                if paused {
                    painter.text(pos2(rr.right(), rr.top() + 10.0), Align2::RIGHT_CENTER, tr(lang, "saved_progress"), theme::font(theme::scale::CAPTION), p.muted);
                    let shown = format!("{}%", (frac * 100.0).floor() as i64);
                    painter.text(pos2(rr.right(), rr.top() + 36.0), Align2::RIGHT_CENTER, shown, theme::font_readout(theme::scale::READOUT), p.text);
                } else {
                    let eta = if frac > 0.01 { Some((elapsed / frac as f64 - elapsed).max(0.0)) } else { None };
                    painter.text(pos2(rr.right(), rr.top() + 10.0), Align2::RIGHT_CENTER, tr(lang, "time_left"), theme::font(theme::scale::CAPTION), p.muted);
                    let value = if batch.stopping || frac >= 0.999 { "--".to_string() } else { progress::format_seconds_opt(eta) };
                    painter.text(pos2(rr.right(), rr.top() + 36.0), Align2::RIGHT_CENTER, value, theme::font_readout(theme::scale::READOUT), p.accent_text);
                }
            }
        } else if let Some(comp) = &self.completion {
            let title_key = if comp.stopped {
                "stopped_by_user"
            } else if comp.failed == 0 {
                "done"
            } else if comp.done == 0 {
                "all_failed"
            } else {
                "partial_done"
            };
            let title_col = if comp.stopped {
                p.text
            } else if comp.failed == 0 {
                p.success
            } else if comp.done == 0 {
                p.danger
            } else {
                p.accent_text
            };
            let title = tr(lang, title_key);
            let title_font = theme::font_semibold(theme::scale::BODY);
            let tr_title = painter.text(pos2(mid_left, top + 25.0), Align2::LEFT_CENTER, title, title_font.clone(), title_col);
            let detail = if comp.stopped {
                tf(
                    lang,
                    "batch_stopped_summary",
                    &[("done", &comp.done.to_string()), ("failed", &comp.failed.to_string()), ("total", &comp.total.to_string())],
                )
            } else if comp.failed > 0 {
                tf(lang, "batch_done_summary_failed", &[("done", &comp.done.to_string()), ("failed", &comp.failed.to_string())])
            } else {
                tf(lang, "batch_done_summary", &[("done", &comp.done.to_string()), ("total", &comp.total.to_string())])
            };
            let detail_col = if !comp.stopped && comp.failed > 0 { p.danger } else { p.muted };
            let detail_font = theme::font(theme::scale::CAPTION);
            let max_w = mid_right - (tr_title.right() + 16.0);
            let detail = self.elide(&painter, &detail, &detail_font, max_w);
            painter.text(pos2(tr_title.right() + 14.0, top + 25.0), Align2::LEFT_CENTER, detail, detail_font, detail_col);
            let frac = if comp.total == 0 { 0.0 } else { comp.done as f32 / comp.total as f32 };
            let fill_col = if comp.stopped {
                p.accent_border
            } else if comp.failed > 0 {
                p.accent
            } else {
                p.success
            };
            self.draw_ruler(&painter, Rect::from_min_size(pos2(mid_left, top + 44.0), vec2(mid_w, 9.0)), frac.clamp(0.0, 1.0), fill_col, true, false, &p);
            if let Some(rr) = readout_rect {
                painter.text(pos2(rr.right(), rr.top() + 10.0), Align2::RIGHT_CENTER, tr(lang, "elapsed"), theme::font(theme::scale::CAPTION), p.muted);
                painter.text(pos2(rr.right(), rr.top() + 36.0), Align2::RIGHT_CENTER, progress::format_seconds(comp.elapsed), theme::font_readout(theme::scale::READOUT), p.accent_text);
            }
        } else {
            let title = self.status_text.clone();
            let title_font = theme::font_semibold(theme::scale::BODY);
            let dot_col = if self.tasks.active_len() == 0 && self.queue.is_empty() { p.faint } else { p.accent };
            painter.circle_filled(pos2(mid_left + 4.0, cy - 8.0), 3.5, dot_col);
            painter.text(pos2(mid_left + 16.0, cy - 8.0), Align2::LEFT_CENTER, title, title_font, p.text);
            let sub_font = theme::font(theme::scale::CAPTION);
            let sub_text = if self.editing.is_some() {
                tr(lang, "finish_edit_before_start").to_string()
            } else if !self.queue.is_empty() {
                tr(lang, "draft_pending_short").to_string()
            } else if self.tasks.active_len() > 0 {
                tf(
                    lang,
                    "footer_tasks_summary",
                    &[
                        ("checked", &self.tasks.checked_count().to_string()),
                        ("total", &self.tasks.active_len().to_string()),
                    ],
                )
            } else {
                tr(lang, "idle_detail").to_string()
            };
            painter.text(pos2(mid_left + 16.0, cy + 11.0), Align2::LEFT_CENTER, sub_text, sub_font, p.faint);
        }

        // ---- lifecycle status strip (bottom, full width).
        painter.rect_filled(status_rect, CornerRadius::ZERO, p.well);
        painter.hline(status_rect.x_range(), status_rect.top() + 0.5, Stroke::new(1.0, p.line));
        let clip = painter.with_clip_rect(status_rect);
        let scy = status_rect.center().y;
        let sx = status_rect.left() + PAD_X;
        match self.lifecycle {
            Lifecycle::Running => {
                // A soft amber light band loops left-to-right inside the strip.
                let time = ctx.input(|i| i.time) as f32;
                let cycle = 1.85f32;
                let phase = (time % cycle) / cycle;
                let travel = status_rect.width() + 220.0;
                let head = status_rect.left() - 110.0 + travel * phase;
                for i in 0..9 {
                    let band_x = head - i as f32 * 14.0;
                    let alpha = (1.0 - i as f32 / 9.0) * 0.16;
                    let band = Rect::from_min_max(
                        pos2(band_x, status_rect.top() + 1.0),
                        pos2(band_x + 18.0, status_rect.bottom()),
                    );
                    let band = band.intersect(status_rect);
                    if band.width() > 0.0 {
                        clip.rect_filled(band, CornerRadius::ZERO, with_alpha(p.accent, alpha));
                    }
                }
                clip.circle_filled(pos2(sx + 4.0, scy), 3.6, p.accent);
                clip.text(
                    pos2(sx + 16.0, scy),
                    Align2::LEFT_CENTER,
                    tr(lang, "lifecycle_running"),
                    theme::font(theme::scale::CAPTION),
                    p.accent_text,
                );
            }
            Lifecycle::Paused => {
                icons::pause(&clip, Rect::from_center_size(pos2(sx + 5.0, scy), Vec2::splat(10.0)), p.muted, 1.2);
                clip.text(
                    pos2(sx + 16.0, scy),
                    Align2::LEFT_CENTER,
                    tr(lang, "lifecycle_paused"),
                    theme::font(theme::scale::CAPTION),
                    p.muted,
                );
            }
            Lifecycle::Stopped => {
                clip.circle_stroke(pos2(sx + 4.0, scy), 3.4, Stroke::new(1.2, p.faint));
                clip.text(
                    pos2(sx + 16.0, scy),
                    Align2::LEFT_CENTER,
                    tr(lang, "lifecycle_stopped"),
                    theme::font(theme::scale::CAPTION),
                    p.muted,
                );
            }
        }
    }


    /// The signature instrument: a darkroom timer scale. Amber fill for live
    /// work, graduated ticks below, and a paper-white cursor riding the edge.
    fn draw_ruler(&self, painter: &egui::Painter, track: Rect, frac: f32, fill_col: Color32, complete: bool, neutral: bool, p: &Palette) {
        let radius = CornerRadius::same((track.height() / 2.0) as u8);
        painter.rect_filled(track, radius, p.well);
        painter.rect_stroke(track, radius, Stroke::new(1.0, p.line), StrokeKind::Inside);
        let frac = frac.clamp(0.0, 1.0);
        let fill_w = track.width() * frac;
        if fill_w > 1.0 {
            let fill = Rect::from_min_size(track.min, vec2(fill_w, track.height()));
            painter.rect_filled(fill, radius, fill_col);
        }
        let tick_top = track.bottom() + 3.0;
        for i in 0..=40 {
            let t = i as f32 / 40.0;
            let x = track.left() + track.width() * t;
            let major = i % 4 == 0;
            let len = if major { 6.0 } else { 3.0 };
            let passed = t <= frac + 1e-4;
            let col = if passed {
                if neutral {
                    if major { p.muted } else { with_alpha(p.muted, 0.68) }
                } else if major {
                    if complete { p.text } else { p.accent_text }
                } else {
                    with_alpha(p.accent_border, 0.95)
                }
            } else if major {
                p.line_strong
            } else {
                p.line
            };
            painter.line_segment([pos2(x, tick_top), pos2(x, tick_top + len)], Stroke::new(if major { 1.3 } else { 1.0 }, col));
        }
        for (t, label) in [(0.0f32, "0"), (0.25, "25"), (0.5, "50"), (0.75, "75"), (1.0, "100")] {
            let x = track.left() + track.width() * t;
            let passed = t <= frac + 1e-4;
            let col = if passed { if complete || neutral { p.muted } else { p.accent_text } } else { p.faint };
            let anchor = if t == 0.0 { Align2::LEFT_TOP } else if t == 1.0 { Align2::RIGHT_TOP } else { Align2::CENTER_TOP };
            painter.text(pos2(x, tick_top + 10.0), anchor, label, theme::font_mono(theme::scale::MICRO), with_alpha(col, 0.9));
        }
        // Cursor.
        let mx = track.left() + track.width() * frac;
        let mcol = if complete { p.text } else { p.text };
        painter.line_segment([pos2(mx, track.top() - 4.0), pos2(mx, track.bottom() + 8.0)], Stroke::new(1.6, mcol));
        painter.circle_filled(pos2(mx, track.top() - 4.0), 2.2, mcol);
    }

    fn draw_discard_edit_dialog(&mut self, ctx: &egui::Context) {
        let p = self.pal.clone();
        let title = self.t("discard_edit_title").to_string();
        let msg = self.t("discard_edit_msg").to_string();
        let discard = self.t("discard_edit_confirm").to_string();
        let keep = self.t("discard_edit_keep").to_string();
        let mut result: Option<bool> = None;
        egui::Window::new(RichText::new(title).font(theme::font_semibold(theme::scale::HEADING)).color(p.text))
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .fixed_size([430.0, 170.0])
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new(msg).font(theme::font(theme::scale::BODY)).color(p.muted));
                ui.add_space(16.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new(discard).font(theme::font(theme::scale::BODY)).color(p.danger)).fill(p.danger_tint).stroke(Stroke::new(1.0, p.danger_border))).clicked() {
                        result = Some(true);
                    }
                    ui.add_space(6.0);
                    if ui.add(egui::Button::new(RichText::new(keep).font(theme::font(theme::scale::BODY)).color(p.text)).fill(p.raised).stroke(Stroke::new(1.0, p.line_strong))).clicked() {
                        result = Some(false);
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            result = Some(false);
        }
        match result {
            Some(true) => self.apply_action(Action::DiscardEditConfirm, ctx),
            Some(false) => self.apply_action(Action::DiscardEditKeep, ctx),
            None => {}
        }
    }

    fn draw_confirm_rerun_dialog(&mut self, ctx: &egui::Context) {
        let p = self.pal.clone();
        let title = self.t("confirm_rerun_title").to_string();
        let n = self.editing.as_ref().and_then(|ed| self.tasks.get(ed.task_id))
            .map(|t| t.inputs.len().to_string()).unwrap_or_default();
        let msg = tf(self.lang, "confirm_rerun_msg", &[("n", &n)]);
        let yes = self.t("confirm_rerun_yes").to_string();
        let exit = self.t("confirm_rerun_exit_view").to_string();
        let mut result: Option<bool> = None;
        egui::Window::new(RichText::new(title).font(theme::font_semibold(theme::scale::HEADING)).color(p.text))
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .fixed_size([450.0, 190.0])
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new(msg).font(theme::font(theme::scale::BODY)).color(p.muted));
                ui.add_space(16.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new(yes).font(theme::font(theme::scale::BODY)).color(p.danger)).fill(p.danger_tint).stroke(Stroke::new(1.0, p.danger_border))).clicked() {
                        result = Some(true);
                    }
                    ui.add_space(6.0);
                    if ui.add(egui::Button::new(RichText::new(exit).font(theme::font(theme::scale::BODY)).color(p.text)).fill(p.raised).stroke(Stroke::new(1.0, p.line_strong))).clicked() {
                        result = Some(false);
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.confirm_rerun_dialog = false;
            self.finish_cancel_task_edit();
        } else if result == Some(true) {
            self.confirm_rerun_dialog = false;
            self.commit_task_snapshot_update();
        } else if result == Some(false) {
            self.confirm_rerun_dialog = false;
            self.finish_cancel_task_edit();
        }
    }

    fn draw_clear_tasks_dialog(&mut self, ctx: &egui::Context) {
        let p = self.pal.clone();
        let title = self.t("clear_tasks_dialog_title").to_string();
        let msg = tf(self.lang, "clear_tasks_dialog_msg", &[("n", &self.tasks.len().to_string())]);
        let yes = self.t("clear_tasks_dialog_confirm").to_string();
        let cancel = self.t("trim_cancel").to_string();
        let mut result: Option<bool> = None;
        egui::Window::new(RichText::new(title).font(theme::font_semibold(theme::scale::HEADING)).color(p.text))
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .fixed_size([450.0, 190.0])
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new(msg).font(theme::font(theme::scale::BODY)).color(p.muted));
                ui.add_space(16.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new(yes).font(theme::font(theme::scale::BODY)).color(p.danger)).fill(p.danger_tint).stroke(Stroke::new(1.0, p.danger_border))).clicked() {
                        result = Some(true);
                    }
                    ui.add_space(6.0);
                    if ui.add(egui::Button::new(RichText::new(cancel).font(theme::font(theme::scale::BODY)).color(p.text)).fill(p.raised).stroke(Stroke::new(1.0, p.line_strong))).clicked() {
                        result = Some(false);
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.clear_tasks_dialog = false;
        } else if result == Some(true) {
            self.clear_tasks_dialog = false;
            self.clear_all_tasks_now();
        } else if result == Some(false) {
            self.clear_tasks_dialog = false;
        }
    }

    fn draw_close_dialog(&mut self, ctx: &egui::Context) {
        let p = self.pal.clone();
        let title = self.t("close_pause_title").to_string();
        let msg = self.t("close_pause_msg").to_string();
        let paused = self.batch.as_ref().map(|b| b.phase == BatchPhase::Paused).unwrap_or(false);
        let stay = self.t(if paused { "keep_paused" } else { "close_confirm_cancel" }).to_string();
        let stop_quit = self.t("close_confirm_quit").to_string();
        let mut result: Option<bool> = None;
        egui::Window::new(RichText::new(title).font(theme::font_semibold(theme::scale::HEADING)).color(p.text))
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .fixed_size([420.0, 170.0])
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new(msg).font(theme::font(theme::scale::BODY)).color(p.muted));
                ui.add_space(16.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new(stop_quit).font(theme::font(theme::scale::BODY)).color(p.danger)).fill(p.danger_tint).stroke(Stroke::new(1.0, p.danger_border))).clicked() {
                        result = Some(true);
                    }
                    ui.add_space(6.0);
                    if ui.add(egui::Button::new(RichText::new(stay).font(theme::font(theme::scale::BODY)).color(p.text)).fill(p.raised).stroke(Stroke::new(1.0, p.line_strong))).clicked() {
                        result = Some(false);
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            result = Some(false);
        }
        match result {
            Some(true) => self.apply_action(Action::CloseDialogQuit, ctx),
            Some(false) => self.apply_action(Action::CloseDialogCancel, ctx),
            None => {}
        }
    }

    }

fn draw_dashed_round_rect(painter: &egui::Painter, rect: Rect, radius: f32, dash: f32, gap: f32, stroke: Stroke) {
    let r = radius.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let (x0, y0, x1, y1) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let mut pts: Vec<Pos2> = Vec::new();
    pts.push(pos2(x0 + r, y0));
    pts.push(pos2(x1 - r, y0));
    let steps = 8;
    for i in 1..=steps {
        let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::FRAC_PI_2 * i as f32 / steps as f32;
        pts.push(pos2(x1 - r + r * a.cos(), y0 + r + r * a.sin()));
    }
    pts.push(pos2(x1, y1 - r));
    for i in 1..=steps {
        let a = std::f32::consts::FRAC_PI_2 * i as f32 / steps as f32;
        pts.push(pos2(x1 - r + r * a.cos(), y1 - r + r * a.sin()));
    }
    pts.push(pos2(x0 + r, y1));
    for i in 1..=steps {
        let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::FRAC_PI_2 * i as f32 / steps as f32;
        pts.push(pos2(x0 + r + r * a.cos(), y1 - r + r * a.sin()));
    }
    pts.push(pos2(x0, y0 + r));
    for i in 1..=steps {
        let a = std::f32::consts::PI + std::f32::consts::FRAC_PI_2 * i as f32 / steps as f32;
        pts.push(pos2(x0 + r + r * a.cos(), y0 + r + r * a.sin()));
    }
    let mut on = true;
    let mut remain = dash;
    let mut prev = pts[0];
    for &next in pts.iter().skip(1) {
        let seg_len = (next - prev).length();
        if seg_len <= f32::EPSILON {
            continue;
        }
        let dir = (next - prev) / seg_len;
        let mut t = 0.0;
        while t < seg_len - 1e-4 {
            let step = remain.min(seg_len - t);
            if on {
                painter.line_segment([prev + dir * t, prev + dir * (t + step)], stroke);
            }
            t += step;
            remain -= step;
            if remain <= 1e-4 {
                on = !on;
                remain = if on { dash } else { gap };
            }
        }
        prev = next;
    }
}

#[cfg(test)]
mod probe_logic_tests {
    use super::{
        backends_for, preferred_backend_in, probe_state_in, record_probe_verdict, settle_probe_selection, ProbeSchedule,
        ProbeState, VideoCodec, ALL_BACKENDS,
    };

    fn table(available: &[&'static str]) -> Vec<(&'static str, ProbeState)> {
        ALL_BACKENDS.iter().map(|b| (b.key, if available.contains(&b.key) { ProbeState::Available } else { ProbeState::Pending })).collect()
    }

    fn reset_codec(avail: &mut [(&'static str, ProbeState)], video: VideoCodec) {
        for backend in backends_for(video) {
            if let Some(slot) = avail.iter_mut().find(|(k, _)| *k == backend.key) {
                slot.1 = ProbeState::Pending;
            }
        }
    }

    fn feed(
        avail: &mut [(&'static str, ProbeState)],
        selected: &mut Option<&'static str>,
        template: VideoCodec,
        manual: &[VideoCodec],
        results: &[(&'static str, bool)],
    ) {
        for (key, ok) in results {
            record_probe_verdict(avail, selected, template, manual, key, *ok);
        }
    }

    #[test]
    fn first_probe_auto_selects_the_first_usable_backend_of_the_shown_codec() {
        let mut avail = table(&[]);
        let mut selected = None;
        // A background codec reporting first must not hijack the selection.
        feed(&mut avail, &mut selected, VideoCodec::H264, &[], &[("hevc_nvidia", true)]);
        assert_eq!(selected, None);
        assert_eq!(preferred_backend_in(&avail, VideoCodec::Hevc), Some("hevc_nvidia"));

        feed(
            &mut avail,
            &mut selected,
            VideoCodec::H264,
            &[],
            &[("h264_nvidia", false), ("h264_amd", false), ("h264_intel", true), ("h264_cpu", true)],
        );
        // Intel arrives first and stays even though CPU is also ready.
        assert_eq!(selected, Some("h264_intel"));
        assert_eq!(settle_probe_selection(&avail, selected, VideoCodec::H264), Some("h264_intel"));
    }

    #[test]
    fn manual_redetect_keeps_the_users_choice_even_when_better_hardware_appears() {
        // Last session: only CPU passed, user's pick is CPU.
        let mut avail = table(&["h264_cpu"]);
        let mut selected = Some("h264_cpu");
        reset_codec(&mut avail, VideoCodec::H264);
        assert_eq!(probe_state_in(&avail, "h264_cpu"), ProbeState::Pending);
        assert!(avail.iter().filter(|(k, _)| backends_for(VideoCodec::H264).any(|b| b.key == *k)).all(|(_, s)| *s == ProbeState::Pending));

        let manual = [VideoCodec::H264];
        feed(
            &mut avail,
            &mut selected,
            VideoCodec::H264,
            &manual,
            &[("h264_nvidia", true), ("h264_amd", false), ("h264_intel", true), ("h264_cpu", true)],
        );
        // No row flipped the pick while the pass was in flight.
        assert_eq!(selected, Some("h264_cpu"));
        assert_eq!(settle_probe_selection(&avail, selected, VideoCodec::H264), Some("h264_cpu"));
    }

    #[test]
    fn manual_redetect_falls_back_in_preference_order_only_after_all_rows_report() {
        // The chosen Intel QSV disappears after re-testing; NVIDIA now works.
        let mut avail = table(&["h264_intel", "h264_cpu"]);
        let mut selected = Some("h264_intel");
        reset_codec(&mut avail, VideoCodec::H264);
        let manual = [VideoCodec::H264];
        feed(
            &mut avail,
            &mut selected,
            VideoCodec::H264,
            &manual,
            &[("h264_nvidia", true), ("h264_amd", false), ("h264_intel", false)],
        );
        // The vanished pick is dropped, but CPU's later "available" must not
        // be auto-selected while NVIDIA is already waiting to be chosen.
        assert_eq!(selected, None);
        feed(&mut avail, &mut selected, VideoCodec::H264, &manual, &[("h264_cpu", true)]);
        assert_eq!(selected, None);
        assert_eq!(settle_probe_selection(&avail, selected, VideoCodec::H264), Some("h264_nvidia"));

        // If no hardware passes, the same rule lands on CPU.
        let mut avail = table(&["h264_intel", "h264_cpu"]);
        let mut selected = Some("h264_intel");
        reset_codec(&mut avail, VideoCodec::H264);
        feed(
            &mut avail,
            &mut selected,
            VideoCodec::H264,
            &manual,
            &[("h264_nvidia", false), ("h264_amd", false), ("h264_intel", false), ("h264_cpu", true)],
        );
        assert_eq!(selected, None);
        assert_eq!(settle_probe_selection(&avail, selected, VideoCodec::H264), Some("h264_cpu"));
    }

    #[test]
    fn settle_never_keeps_a_backend_from_another_codec_or_a_still_pending_one() {
        let avail = table(&["h264_intel", "h264_cpu", "hevc_cpu"]);
        // Selected belongs to H.264 while HEVC is shown: HEVC gets its own pick.
        assert_eq!(settle_probe_selection(&avail, Some("h264_intel"), VideoCodec::Hevc), Some("hevc_cpu"));
        // A pending row is not usable even if its key is still selected.
        assert_eq!(settle_probe_selection(&avail, Some("h264_amd"), VideoCodec::H264), Some("h264_intel"));
        // Nothing available at all settles to no selection.
        let none = table(&[]);
        assert_eq!(preferred_backend_in(&none, VideoCodec::Av1), None);
        assert_eq!(settle_probe_selection(&none, Some("nvidia"), VideoCodec::Av1), None);
    }

    #[test]
    fn launch_pass_visits_every_codec_once_starting_with_the_restored_template() {
        let mut plan = ProbeSchedule::default();
        let order = plan.start_pass(VideoCodec::Hevc, true);
        assert_eq!(order, vec![VideoCodec::Hevc, VideoCodec::H264, VideoCodec::Av1, VideoCodec::Vp9, VideoCodec::ProRes]);
        let mut seen = Vec::new();
        while let Some((generation, job)) = plan.next_job() {
            assert_eq!(generation, plan.generation);
            // Only the restored template's codec prints the FFmpeg banner.
            assert_eq!(job.report_version, job.video == VideoCodec::Hevc);
            seen.push(job.video);
        }
        assert_eq!(seen, order);
        assert!(plan.next_job().is_none());
    }

    #[test]
    fn codec_switch_bumps_a_queued_codec_without_duplicating_or_restarting_a_pass() {
        let mut plan = ProbeSchedule::default();
        let order = plan.start_pass(VideoCodec::H264, false);
        let (generation, first) = plan.next_job().unwrap();
        assert_eq!(first.video, VideoCodec::H264);
        // H.264 is already running; asking for it again must not queue a second run.
        plan.bump(VideoCodec::H264);
        // ProRes is last in the sweep; switching to it moves it to the front.
        plan.bump(VideoCodec::ProRes);
        // Asking twice for the same waiting codec keeps a single entry.
        plan.bump(VideoCodec::ProRes);
        let mut seen = vec![first.video];
        while let Some((g, job)) = plan.next_job() {
            assert_eq!(g, generation);
            assert!(!job.report_version);
            seen.push(job.video);
        }
        assert_eq!(seen[..3], [VideoCodec::H264, VideoCodec::ProRes, VideoCodec::Hevc]);
        assert_eq!(seen.len(), order.len());
        assert_eq!(seen.iter().filter(|v| **v == VideoCodec::H264).count(), 1);
        assert_eq!(seen.iter().filter(|v| **v == VideoCodec::ProRes).count(), 1);
        // The rest of the sweep keeps its normal order behind the bumped codec.
        assert_eq!(seen[3..], [VideoCodec::Av1, VideoCodec::Vp9]);
    }

    #[test]
    fn a_new_pass_invalidates_events_still_in_flight_from_the_previous_one() {
        let mut plan = ProbeSchedule::default();
        plan.start_pass(VideoCodec::H264, true);
        let (old, _) = plan.next_job().unwrap();
        assert!(plan.is_current(old));
        let order = plan.start_pass(VideoCodec::Av1, false);
        assert_eq!(order, vec![VideoCodec::Av1, VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Vp9, VideoCodec::ProRes]);
        assert!(!plan.is_current(old), "late verdicts from the replaced pass must be dropped");
        let (new, job) = plan.next_job().unwrap();
        assert!(plan.is_current(new));
        assert_eq!(job.video, VideoCodec::Av1);
        assert!(!job.report_version, "a manual re-detect does not re-print the launch banner");
        let mut seen = vec![job.video];
        while let Some((g, job)) = plan.next_job() {
            assert_eq!(g, new);
            seen.push(job.video);
        }
        assert_eq!(seen.len(), VideoCodec::ALL.len());
    }
}

/// Real-FFmpeg checks for the launch sweep and manual re-detect. Ignored by
/// default like every E2E: run explicitly when touching encoder probing.
#[cfg(test)]
mod live_probe_tests {
    use super::*;

    fn live_app() -> ConverterApp {
        let ffmpeg = Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor").join("ffmpeg").join("ffmpeg.exe");
        assert!(ffmpeg.is_file(), "bundled trial FFmpeg is required for live probe tests: {}", ffmpeg.display());
        ConverterApp::from_saved(
            settings::SavedState::from_map(&serde_json::Map::new()),
            ffmpeg.to_string_lossy().into_owned(),
            FfmpegSource::Vendor,
            None,
            Lang::En,
            ThemeKind::Dark,
        )
    }

    fn pump_until_all_probed(app: &mut ConverterApp, ctx: &egui::Context) {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            app.poll_probe(ctx);
            if app.probe_done.len() == VideoCodec::ALL.len() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for every codec: started={:?} done={:?}",
                app.probe_started,
                app.probe_done
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_worker_idle(app: &ConverterApp) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let idle = {
                let plan = lock_schedule(&app.probe_schedule);
                !plan.worker_active && plan.queue.is_empty() && plan.urgent.is_empty()
            };
            if idle {
                return;
            }
            assert!(Instant::now() < deadline, "probe worker did not go idle");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "real FFmpeg trial encodes (vendor/ffmpeg/ffmpeg.exe)"]
    fn launch_pass_probes_every_codec_without_any_template_switch_and_caches_the_verdicts() {
        let mut app = live_app();
        let ctx = egui::Context::default();
        assert_eq!(app.template.video, VideoCodec::H264, "a fresh draft starts on H.264");
        app.start_probe_pass(app.template.video, true);
        let launch_generation = lock_schedule(&app.probe_schedule).generation;
        // No template was ever switched: the launch sweep alone must fill the
        // rows of every codec, not just the restored template's.
        pump_until_all_probed(&mut app, &ctx);
        assert_eq!(app.probe_started.len(), VideoCodec::ALL.len());
        for backend in ALL_BACKENDS {
            assert_ne!(app.probe_state(backend.key), ProbeState::Pending, "{} was never trial-run", backend.key);
        }
        let selected = app.selected_backend.expect("the launch codec settled on a backend");
        assert_eq!(backend_by_key(selected).map(|b| b.video), Some(VideoCodec::H264));
        assert_eq!(app.probe_state(selected), ProbeState::Available);
        wait_worker_idle(&app);
        // Every codec already holds a cached verdict, so switching templates
        // picks from those results without restarting or re-running the pass.
        for video in VideoCodec::ALL {
            assert!(app.codec_probe_done(video));
            assert!(!app.codec_probe_running(video));
            let pick = app.preferred_backend(video).unwrap_or_else(|| panic!("{video:?} has no available backend"));
            assert_eq!(app.probe_state(pick), ProbeState::Available);
        }
        assert_eq!(lock_schedule(&app.probe_schedule).generation, launch_generation);
        assert!(app.manual_reprobes.is_empty());
    }

    #[test]
    #[ignore = "real FFmpeg trial encodes (vendor/ffmpeg/ffmpeg.exe)"]
    fn manual_redetect_retests_every_codec_and_drops_late_verdicts_from_the_replaced_pass() {
        let mut app = live_app();
        let ctx = egui::Context::default();
        app.start_probe_pass(app.template.video, true);
        pump_until_all_probed(&mut app, &ctx);
        wait_worker_idle(&app);
        let first_generation = lock_schedule(&app.probe_schedule).generation;
        let before: Vec<(&'static str, ProbeState)> = app.availability.clone();

        app.redetect_backends(&ctx);
        let second_generation = lock_schedule(&app.probe_schedule).generation;
        assert_ne!(second_generation, first_generation);
        assert!(app.probe_done.is_empty());
        assert_eq!(app.probe_started.len(), VideoCodec::ALL.len());
        assert_eq!(app.manual_reprobes.len(), VideoCodec::ALL.len());
        for backend in ALL_BACKENDS {
            assert_eq!(app.probe_state(backend.key), ProbeState::Pending, "{} was not reset", backend.key);
        }

        // A verdict that was still travelling from the replaced pass must be
        // ignored even if it contradicts the fresh result.
        let key = app.selected_backend.expect("incumbent kept during manual re-detect");
        let fresh = before.iter().find(|(k, _)| *k == key).map(|(_, s)| *s).unwrap();
        let stale = if fresh == ProbeState::Available { false } else { true };
        app.probe_tx.send(ProbeEvent::Backend { generation: first_generation, key, available: stale }).unwrap();
        app.poll_probe(&ctx);
        assert_eq!(app.probe_state(key), ProbeState::Pending, "stale generation leaked into the ledger");

        pump_until_all_probed(&mut app, &ctx);
        wait_worker_idle(&app);
        for backend in ALL_BACKENDS {
            assert_ne!(app.probe_state(backend.key), ProbeState::Pending, "{} was not re-tested", backend.key);
        }
        let selected = app.selected_backend.expect("re-detect settled on a backend");
        assert_eq!(backend_by_key(selected).map(|b| b.video), Some(VideoCodec::H264));
        assert_eq!(app.probe_state(selected), ProbeState::Available);
        assert!(app.manual_reprobes.is_empty());
    }
}

#[cfg(test)]
mod log_format_tests {
    use super::{clock_stamp, LogLine, LogTone};

    #[test]
    fn every_log_entry_carries_a_zero_padded_wall_clock_stamp() {
        assert_eq!(clock_stamp(0, 5, 9), "00:05:09");
        assert_eq!(clock_stamp(23, 59, 58), "23:59:58");
        let entry = LogLine { stamp: clock_stamp(9, 7, 3), text: "失败: C:\\视频\\a.mp4\nsecond line".into(), tone: LogTone::Bad };
        assert_eq!(entry.plain(), "[09:07:03] 失败: C:\\视频\\a.mp4\nsecond line");
    }
}

#[cfg(test)]
mod task_ui_state_tests {
    use super::*;
    use crate::formats::{template_by_id, ProResProfile};
    use crate::p0::FrameRange;
    use serde_json::Map;
    use std::sync::Mutex;

    static OPENED_FOLDERS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static REVEALED_FILES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// These two recorders are process-global test sinks. Tests that clear and
    /// assert them must hold this guard for the whole clear/act/assert span.
    static EXPLORER_RECORDER_TESTS: Mutex<()> = Mutex::new(());
    static SUCCESS_NOTICES: Mutex<Vec<(String, String, u8)>> = Mutex::new(Vec::new());

    /// Default sink for unrelated state tests: never show real OS notices or
    /// touch the shared recorder another test may be asserting.
    fn ignore_success_notice(_title: &str, _body: &str, _volume: u8) -> bool {
        false
    }

    fn record_success_notice(title: &str, body: &str, volume: u8) -> bool {
        SUCCESS_NOTICES.lock().unwrap().push((title.to_string(), body.to_string(), volume));
        true
    }

    fn success_notices() -> Vec<(String, String, u8)> {
        SUCCESS_NOTICES.lock().unwrap().clone()
    }

    static VOLUME_PREVIEWS: Mutex<Vec<u8>> = Mutex::new(Vec::new());

    fn ignore_sound_preview(_volume: u8) -> bool {
        false
    }

    fn record_sound_preview(volume: u8) -> bool {
        VOLUME_PREVIEWS.lock().unwrap().push(volume);
        true
    }

    fn volume_previews() -> Vec<u8> {
        VOLUME_PREVIEWS.lock().unwrap().clone()
    }

    fn record_opened_folder(path: &str) {
        OPENED_FOLDERS.lock().unwrap().push(path.to_string());
    }

    fn opened_folders() -> Vec<String> {
        OPENED_FOLDERS.lock().unwrap().clone()
    }

    fn record_revealed_file(path: &str) {
        REVEALED_FILES.lock().unwrap().push(path.to_string());
    }

    fn revealed_files() -> Vec<String> {
        REVEALED_FILES.lock().unwrap().clone()
    }

    pub(super) fn test_app() -> ConverterApp {
        let mut app = ConverterApp::from_saved(
            settings::SavedState::from_map(&Map::new()),
            String::new(),
            FfmpegSource::Missing,
            None,
            Lang::En,
            ThemeKind::Dark,
        );
        // Pretend every codec has already been probed so snapshot editing
        // never spawns a background ffmpeg probe from a unit test.
        app.probe_done = VideoCodec::ALL.to_vec();
        app.availability = ALL_BACKENDS.iter().map(|b| (b.key, ProbeState::Available)).collect();
        app.template = template_by_id("h264-mp4").unwrap();
        app.selected_backend = Some("h264_cpu");
        app.output_text = "H:/anque-task-tests/out".to_string();
        app.reveal_result = record_revealed_file;
        app.notify_success = ignore_success_notice;
        app.play_sound_preview = ignore_sound_preview;
        app
    }

    pub(super) fn push_draft(app: &mut ConverterApp, path: &str) -> ItemId {
        let id = app.next_item_id;
        app.next_item_id += 1;
        app.queue.push(FileItem::from_path(id, path.to_string()));
        id
    }

    #[test]
    fn explorer_right_click_paths_join_the_draft_in_one_window_and_duplicates_are_reported() {
        let dir = std::env::temp_dir().join(format!("anque-shell-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("第1集 片头 4K.MP4");
        let second = dir.join("Episode 02, Part 2.mkv");
        let third = dir.join("番外 花絮.webm");
        let not_video = dir.join("说明.txt");
        let missing = dir.join("已经被删除.mp4");
        for file in [&first, &second, &third, &not_video] {
            std::fs::write(file, b"fixture").unwrap();
        }
        let raw = |p: &std::path::Path| format!("\"{}\"", p.to_string_lossy());

        let mut app = test_app();
        app.lang = Lang::Zh;
        app.handle_shell_open_paths(vec![
            raw(&first),
            raw(&second),
            raw(&not_video),
            raw(&missing),
            first.to_string_lossy().into_owned(),
        ]);
        let listed: Vec<String> = app.queue.iter().map(|f| f.path.clone()).collect();
        assert_eq!(
            listed,
            vec![first.to_string_lossy().into_owned(), second.to_string_lossy().into_owned(), missing.to_string_lossy().into_owned()],
            "video extensions keep order; a missing source is reported at preflight instead of being silently dropped, and repeats do not enter the list"
        );
        assert_eq!(app.queue.len(), 3);
        assert_eq!(app.status_text, "已从右键菜单添加 3 个文件 · 列表共 3 个");
        assert!(app.notice.is_some(), "unsupported .txt pick produces a visible notice");
        assert!(app.tasks.tasks().is_empty(), "right-click only fills the draft; it never starts or queues encoding by itself");

        // Forwarding from a second invocation later hits the same live list.
        app.handle_shell_open_paths(vec![raw(&second), raw(&first)]);
        assert_eq!(app.queue.len(), 3);
        assert_eq!(app.status_text, "所选 2 个文件已在列表中 · 共 3 个");
        app.handle_shell_open_paths(vec![raw(&third)]);
        assert_eq!(app.queue.len(), 4);
        assert_eq!(app.queue[3].path, third.to_string_lossy());
        assert_eq!(app.status_text, "已从右键菜单添加 1 个文件 · 列表共 4 个");
        app.lang = Lang::En;
        let fourth = dir.join("Episode 04.mov");
        std::fs::write(&fourth, b"fixture").unwrap();
        app.handle_shell_open_paths(vec![raw(&fourth)]);
        assert_eq!(app.status_text, "Added 1 file(s) from the right-click menu · 5 in the list");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn double_clicking_a_completed_task_reveals_its_first_published_result_file() {
        let _recorder_guard = EXPLORER_RECORDER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("anque-task-reveal-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let first_result = base.join("成片 第一集.mp4");
        let second_result = base.join("成片 第二集.mp4");
        std::fs::write(&first_result, b"first").unwrap();
        std::fs::write(&second_result, b"second").unwrap();

        let mut app = test_app();
        app.output_text = base.to_string_lossy().into_owned();
        app.open_folder = record_opened_folder;
        app.reveal_result = record_revealed_file;
        OPENED_FOLDERS.lock().unwrap().clear();
        REVEALED_FILES.lock().unwrap().clear();
        let ids: Vec<ItemId> = ["a.mp4", "b.mp4", "c.mp4"].iter().map(|n| push_draft(&mut app, &format!("H:/src/{n}"))).collect();
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        app.tasks.mark_completed(id, 2, 1);
        let mut failed = FileItem::from_path(ids[0], "H:/src/a.mp4".into());
        failed.status = RowStatus::Failed { detail: "boom".into(), reason: None };
        let mut first = FileItem::from_path(ids[1], "H:/src/b.mp4".into());
        first.status = RowStatus::Done { final_path: first_result.to_string_lossy().into_owned() };
        let mut second = FileItem::from_path(ids[2], "H:/src/c.mp4".into());
        second.status = RowStatus::Done { final_path: second_result.to_string_lossy().into_owned() };
        app.task_results.insert(id, vec![failed, first, second]);

        let ctx = egui::Context::default();
        app.apply_action(Action::TaskCardDoubleClicked(id), &ctx);
        assert_eq!(revealed_files(), vec![first_result.to_string_lossy().into_owned()], "the first successful result is selected even when an earlier input failed");
        assert!(opened_folders().is_empty(), "a completed task with a published file reveals that file instead of opening an unselected folder");
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Completed { done: 2, failed: 1 });
        assert!(app.notice.is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fresh_launch_keeps_only_preferences_and_ignores_legacy_recipe_settings() {
        let dir = std::env::temp_dir().join(format!("anque-fresh-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = serde_json::json!({
            "output_dir": dir.to_string_lossy(),
            "concurrency": 4,
            "language": "ja",
            "theme": "light",
            "encoder": "hevc_nvenc",
            "output_template": "av1-webm",
            "quality": "high",
            "resolution": "1080p",
            "file_name_mode": "custom",
            "custom_name": "不该被记住的名字",
            "prores_profile": "4444_xq",
            "output_content": "audio_only",
            "audio_format": "flac",
            "remux_only": true,
            "loudness": true
        })
        .as_object()
        .unwrap()
        .clone();
        let saved = settings::SavedState::from_map(&legacy);
        assert_eq!(saved.concurrency, 4);
        let app = ConverterApp::from_saved(saved, String::new(), FfmpegSource::Missing, None, Lang::Ja, ThemeKind::Light);
        // Long-lived preferences survive.
        assert_eq!(app.output_text, dir.to_string_lossy());
        assert_eq!(app.concurrency, 4);
        assert_eq!(app.lang, Lang::Ja);
        assert_eq!(app.theme, ThemeKind::Light);
        // Every recipe field of the new-task draft starts at product defaults.
        assert_eq!(app.template.id, "h264-mp4");
        assert_eq!(app.quality, Quality::DEFAULT);
        assert_eq!(app.resolution, Resolution::DEFAULT);
        assert_eq!(app.file_name_mode, FileNameMode::DEFAULT);
        assert!(app.custom_name.is_empty() && !app.custom_name_dirty, "a custom filename choice/text is never remembered across launches");
        assert_eq!(app.prores_profile, ProResProfile::DEFAULT);
        assert_eq!(app.output_content, OutputContent::DEFAULT);
        assert_eq!(app.audio_format, AudioFormat::DEFAULT);
        assert!(!app.remux_only);
        assert!(!app.loudness);
        assert!(app.copy_video_stream, "Separate's fast video-copy choice starts enabled");
        assert_eq!(app.selected_backend, None);
        assert!(app.queue.is_empty() && app.extras.is_empty());
        assert!(app.tasks.is_empty() && app.task_results.is_empty() && app.editing.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn background_update_check_never_disables_the_workspace_or_file_drops() {
        let mut app = test_app();
        app.update_phase = UpdatePhase::Checking;
        assert!(app.update_needs_poll(), "the completed check still needs polling each frame");
        assert!(!app.is_updating(), "checking is background work, not an install");
        assert!(!had_modal_overlay(&app), "a pending background check must not dim the UI or swallow OS drops");
        // Only actual install activity owns input like a modal.
        app.update_phase = UpdatePhase::Downloading { received: 1, total: 10 };
        assert!(had_modal_overlay(&app));
        // If the checking worker disappears without a result, polling settles
        // to Idle rather than leaving a permanent fake overlay behind.
        let (tx, rx) = mpsc::channel();
        drop(tx);
        app.update_phase = UpdatePhase::Checking;
        app.update_rx = Some(rx);
        let ctx = egui::Context::default();
        app.poll_update(&ctx);
        assert_eq!(app.update_phase, UpdatePhase::Idle);
        assert!(app.update_rx.is_none());
        assert!(app.update_check_error.is_some());
        assert!(!had_modal_overlay(&app));
    }

    #[test]
    fn custom_filename_defaults_from_first_file_is_sanitized_frozen_and_forgotten_by_each_new_task() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        push_draft(&mut app, "D:/片库/旅行.final.MKV");
        app.apply_action(Action::SetFileNameMode(FileNameMode::Custom), &ctx);
        assert_eq!(app.file_name_mode, FileNameMode::Custom);
        assert_eq!(app.custom_name, "旅行.final", "selecting Custom pre-fills the first file's main name");
        assert!(!app.custom_name_dirty);
        assert_eq!(app.now_params().custom_name, "旅行.final");

        // A different first file updates an untouched default, but never
        // overwrites text the user edited.
        app.custom_name = r#"成片:第一集?"#.to_string();
        app.custom_name_dirty = true;
        let dirty = app.now_params();
        assert_eq!(dirty.file_name_mode, FileNameMode::Custom);
        assert_eq!(dirty.custom_name, "成片_第一集_", "typed filename is safe before planning or running");
        app.enqueue_draft_task();
        let frozen = app.tasks.tasks()[0].params.clone();
        assert_eq!(frozen.file_name_mode, FileNameMode::Custom);
        assert_eq!(frozen.custom_name, "成片_第一集_");
        assert_eq!(app.file_name_mode, FileNameMode::Original, "the next draft returns to Original");
        assert!(app.custom_name.is_empty() && !app.custom_name_dirty);

        // A fresh task starts over: no stale custom text or mode, and
        // choosing Custom again reads the new first file.
        push_draft(&mut app, "D:/新素材/新的开始.mp4");
        assert_eq!(app.now_params().file_name_mode, FileNameMode::Original);
        assert!(app.now_params().custom_name.is_empty());
        app.apply_action(Action::SetFileNameMode(FileNameMode::Custom), &ctx);
        assert_eq!(app.custom_name, "新的开始");
        app.file_name_mode = FileNameMode::RandomSuffix;
        app.enqueue_draft_task();
        assert_eq!(app.file_name_mode, FileNameMode::Original, "RandomSuffix is per-task draft too");
        assert!(app.custom_name.is_empty());

        let record = settings::SettingsRecord { output_dir: "D:/out", concurrency: 1, language: "zh", theme: "light", window_size: None, notify_on_success: true, notify_volume: 75, ui_scale: UiScale::Standard, context_menu_enabled: true, verify_output_integrity: false };
        let persisted = record.to_map();
        assert!(!persisted.contains_key("custom_name") && !persisted.contains_key("file_name_mode"));
    }

    #[test]
    fn draft_row_double_click_and_context_menu_open_source_and_output_folders() {
        // Regression: every row gesture must reach the injected Explorer
        // callbacks. Recorder sinks keep this pointer test headless; the
        // Windows launch flags themselves are guarded in explorer.rs.
        fn texts(shape: &egui::Shape, out: &mut Vec<(String, Pos2, Vec2)>) {
            match shape {
                egui::Shape::Text(t) => {
                    let painted = t.galley.rect.translate(t.pos.to_vec2());
                    out.push((t.galley.text().to_string(), painted.min, painted.size()));
                }
                egui::Shape::Vec(items) => {
                    for item in items {
                        texts(item, out);
                    }
                }
                _ => {}
            }
        }
        fn stroke(button: egui::PointerButton, pos: Pos2, pressed: bool) -> egui::Event {
            egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE }
        }
        let mut app = test_app();
        app.lang = Lang::Zh;
        app.output_text = "H:/anque-task-tests/输出 文件夹".into();
        app.open_folder = record_opened_folder;
        app.reveal_result = record_revealed_file;
        let _guard = EXPLORER_RECORDER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        OPENED_FOLDERS.lock().unwrap().clear();
        REVEALED_FILES.lock().unwrap().clear();
        let source = "H:/anque-task-tests/源 文件夹/测试 片段.mp4";
        push_draft(&mut app, source);
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx, Lang::Zh);
        theme::install_style(&ctx, ThemeKind::Dark);
        let run = |app: &mut ConverterApp, time: f64, events: Vec<egui::Event>| -> Vec<(String, Pos2, Vec2)> {
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1500.0, 960.0)));
            input.time = Some(time);
            input.events = events;
            let ui_ctx = ctx.clone();
            let mut output = ctx.run_ui(input, |ui| app.update_ui(ui, &ui_ctx, None));
            output.textures_delta.clear();
            let mut out = Vec::new();
            for clipped in &output.shapes {
                texts(&clipped.shape, &mut out);
            }
            out
        };
        let first = run(&mut app, 0.0, vec![]);
        let name = first.iter().find(|(t, _, _)| t.contains("测试 片段")).unwrap_or_else(|| panic!("missing row text: {:?}", first.iter().map(|x| &x.0).collect::<Vec<_>>()));
        let pos = pos2(name.1.x + 24.0, name.1.y + name.2.y + 8.0);

        // First click only selects the draft row.
        run(&mut app, 0.1, vec![egui::Event::PointerMoved(pos)]);
        run(&mut app, 0.11, vec![stroke(egui::PointerButton::Primary, pos, true)]);
        run(&mut app, 0.12, vec![stroke(egui::PointerButton::Primary, pos, false)]);
        assert_eq!(app.selected.len(), 1, "the first click selects the draft row");
        assert!(revealed_files().is_empty(), "a single click must not launch Explorer");
        assert!(opened_folders().is_empty());

        // The second click inside the double-click window reveals the source.
        run(&mut app, 0.2, vec![stroke(egui::PointerButton::Primary, pos, true)]);
        run(&mut app, 0.21, vec![stroke(egui::PointerButton::Primary, pos, false)]);
        assert_eq!(revealed_files(), vec![source.to_string()], "double-clicking a draft row opens its source file in Explorer");
        assert!(opened_folders().is_empty(), "double-clicking a draft row opens the source, not the output folder");

        let click_item = |app: &mut ConverterApp, time: f64, texts: &[(String, Pos2, Vec2)], label: &str| {
            let (_, p, s) = texts.iter().find(|(t, _, _)| t == label).unwrap_or_else(|| panic!("missing open menu item {label}"));
            let at = pos2(p.x + s.x * 0.5, p.y + s.y * 0.5);
            run(app, time, vec![egui::Event::PointerMoved(at)]);
            run(app, time + 0.01, vec![stroke(egui::PointerButton::Primary, at, true)]);
            run(app, time + 0.02, vec![stroke(egui::PointerButton::Primary, at, false)]);
        };

        // Right-click > Open source file folder.
        let rpos = pos2(pos.x + 12.0, pos.y);
        run(&mut app, 1.0, vec![egui::Event::PointerMoved(rpos)]);
        run(&mut app, 1.01, vec![stroke(egui::PointerButton::Secondary, rpos, true)]);
        run(&mut app, 1.02, vec![stroke(egui::PointerButton::Secondary, rpos, false)]);
        let menu = run(&mut app, 1.03, vec![]);
        let reveal_label = tr(Lang::Zh, "menu_reveal");
        let output_label = tr(Lang::Zh, "menu_open_output");
        assert!(menu.iter().any(|(t, _, _)| t == reveal_label), "the draft context menu offers source reveal");
        assert!(menu.iter().any(|(t, _, _)| t == output_label), "the draft context menu offers the output folder");
        click_item(&mut app, 1.2, &menu, reveal_label);
        assert_eq!(revealed_files(), vec![source.to_string(), source.to_string()], "the context-menu source action reveals the selected draft file");
        assert!(opened_folders().is_empty());

        // Right-click > Open output folder, through the same real popup path.
        let rpos = pos2(pos.x + 20.0, pos.y);
        run(&mut app, 2.0, vec![egui::Event::PointerMoved(rpos)]);
        run(&mut app, 2.01, vec![stroke(egui::PointerButton::Secondary, rpos, true)]);
        run(&mut app, 2.02, vec![stroke(egui::PointerButton::Secondary, rpos, false)]);
        let menu = run(&mut app, 2.03, vec![]);
        click_item(&mut app, 2.2, &menu, output_label);
        assert_eq!(opened_folders(), vec![r"H:\anque-task-tests\输出 文件夹".to_string()], "the context-menu output action opens the clean draft destination folder");
        assert_eq!(revealed_files().len(), 2, "opening the output folder does not reveal the source");
        assert_eq!(app.queue.len(), 1, "opening Explorer never removes or rewrites the draft");
    }

    #[test]
    fn footer_output_folder_shortcut_opens_the_current_destination_folder() {
        // Regression: the bottom-right icon is a separate hit target from the
        // draft-row menu and task cards. Clicking it with no files loaded must
        // route to the Explorer callback with the current clean output folder.
        fn stroke(button: egui::PointerButton, pos: Pos2, pressed: bool) -> egui::Event {
            egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE }
        }
        let mut app = test_app();
        app.lang = Lang::Zh;
        app.output_text = "H:/anque-task-tests/输出 文件夹".into();
        app.open_folder = record_opened_folder;
        let _guard = EXPLORER_RECORDER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        OPENED_FOLDERS.lock().unwrap().clear();
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx, Lang::Zh);
        theme::install_style(&ctx, ThemeKind::Dark);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1500.0, 960.0));
        let run = |app: &mut ConverterApp, time: f64, events: Vec<egui::Event>| {
            let mut input = egui::RawInput::default();
            input.screen_rect = Some(screen);
            input.time = Some(time);
            input.events = events;
            let ui_ctx = ctx.clone();
            let mut output = ctx.run_ui(input, |ui| app.update_ui(ui, &ui_ctx, None));
            output.textures_delta.clear();
        };
        run(&mut app, 0.0, vec![]);
        // Same layout as draw_footer: pad from the right edge, icon centered
        // in the transport row above the status strip.
        let at = pos2(screen.right() - PAD_X - 18.0, screen.bottom() - STATUS_BAR_H - (FOOTER_H - STATUS_BAR_H) * 0.5);
        run(&mut app, 0.1, vec![egui::Event::PointerMoved(at)]);
        run(&mut app, 0.11, vec![stroke(egui::PointerButton::Primary, at, true)]);
        run(&mut app, 0.12, vec![stroke(egui::PointerButton::Primary, at, false)]);
        assert_eq!(opened_folders(), vec![r"H:\anque-task-tests\输出 文件夹".to_string()], "the footer shortcut opens the current output folder even with an empty draft");
        assert!(app.queue.is_empty() && app.tasks.is_empty(), "opening the output folder never adds, queues or edits work");
    }

    #[test]
    fn task_card_double_click_opens_its_own_output_folder_without_touching_draft_or_editor() {
        let _recorder_guard = EXPLORER_RECORDER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("anque-task-double-click-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let out_a = base.join("first output");
        let out_b = base.join("second output");
        let out_draft = base.join("current draft destination");
        let out_missing = base.join("not-created-yet");
        std::fs::create_dir_all(&out_a).unwrap();
        std::fs::create_dir_all(&out_b).unwrap();

        let mut app = test_app();
        app.open_folder = record_opened_folder;
        OPENED_FOLDERS.lock().unwrap().clear();
        let ctx = egui::Context::default();

        // Two sealed tasks with different frozen destinations. The first has
        // already published its output; the second is still waiting to run.
        push_draft(&mut app, "H:/src/a.mp4");
        app.quality = Quality::High;
        app.output_text = out_a.to_string_lossy().into_owned();
        app.enqueue_draft_task();
        let first = app.tasks.tasks()[0].id;
        let first_dir = app.tasks.get(first).unwrap().params.output_dir.clone();
        app.tasks.mark_completed(first, 1, 0);

        push_draft(&mut app, "H:/src/b.mp4");
        app.quality = Quality::Low;
        app.output_text = out_b.to_string_lossy().into_owned();
        app.enqueue_draft_task();
        let second = app.tasks.tasks()[1].id;
        let second_dir = app.tasks.get(second).unwrap().params.output_dir.clone();
        assert_ne!(first_dir, second_dir);

        // A separate un-enqueued draft, pointed at a third location with its
        // own recipe. Opening task folders must leave all of it untouched.
        push_draft(&mut app, "H:/src/c.mp4");
        app.quality = Quality::Medium;
        app.template = template_by_id("h264-mkv").unwrap();
        app.selected_backend = Some("h264_intel");
        app.output_text = out_draft.to_string_lossy().into_owned();
        let draft_params = app.now_params();

        app.apply_action(Action::TaskCardDoubleClicked(first), &ctx);
        assert_eq!(opened_folders(), vec![first_dir.clone()]);
        assert!(app.editing.is_none(), "double-click must not enter snapshot editing");
        assert_eq!(app.tasks.get(first).unwrap().state, TaskState::Completed { done: 1, failed: 0 });
        assert_eq!(app.tasks.get(second).unwrap().state, TaskState::Queued);

        // A queued task opens its own destination too, not the current draft's
        // folder and not the previous task's folder.
        app.apply_action(Action::TaskCardDoubleClicked(second), &ctx);
        assert_eq!(opened_folders(), vec![first_dir.clone(), second_dir.clone()]);
        assert!(app.editing.is_none());
        let draft_now = app.now_params();
        assert_eq!(draft_now.output_dir, draft_params.output_dir);
        assert_eq!(draft_now.quality, Quality::Medium);
        assert_eq!(draft_now.template.id, "h264-mkv");
        assert_eq!(draft_now.backend_key, "h264_intel");
        assert_eq!(app.queue.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["H:/src/c.mp4"]);
        assert_eq!(app.tasks.get(second).unwrap().state, TaskState::Queued, "opening a folder never runs or edits the task");

        // Explicit editing still works, and a double-click while an edit is
        // dirty opens the requested folder without saving, cancelling, or
        // switching the working copy.
        app.apply_action(Action::BeginEditTask(second), &ctx);
        assert_eq!(app.editing.as_ref().map(|e| e.task_id), Some(second));
        app.quality = Quality::High;
        assert!(app.edit_is_dirty());
        app.apply_action(Action::TaskCardDoubleClicked(first), &ctx);
        assert_eq!(opened_folders(), vec![first_dir.clone(), second_dir.clone(), first_dir.clone()]);
        assert_eq!(app.editing.as_ref().map(|e| e.task_id), Some(second));
        assert!(app.edit_is_dirty());
        assert_eq!(app.quality, Quality::High);
        assert_eq!(app.queue.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["H:/src/b.mp4"]);
        assert_eq!(app.tasks.get(first).unwrap().params.output_dir, first_dir);
        assert_eq!(app.tasks.get(first).unwrap().state, TaskState::Completed { done: 1, failed: 0 });
        assert_eq!(app.tasks.get(second).unwrap().params.quality, Quality::Low);
        app.finish_cancel_task_edit();
        assert!(app.editing.is_none());
        assert_eq!(app.now_params().output_dir, draft_params.output_dir);
        assert_eq!(app.now_params().quality, Quality::Medium);
        assert_eq!(app.queue.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["H:/src/c.mp4"]);

        // A task whose folder has not been created gets an explanation and no
        // Explorer launch; a click never creates directories on its own.
        push_draft(&mut app, "H:/src/d.mp4");
        app.output_text = out_missing.to_string_lossy().into_owned();
        app.enqueue_draft_task();
        let third = app.tasks.tasks()[2].id;
        let missing_dir = app.tasks.get(third).unwrap().params.output_dir.clone();
        let launches_before = opened_folders();
        app.apply_action(Action::TaskCardDoubleClicked(third), &ctx);
        assert_eq!(opened_folders(), launches_before);
        assert!(app.editing.is_none());
        let notice = app.notice.as_ref().expect("missing task folder is explained in place");
        assert_eq!(notice.kind, NoticeKind::Info);
        assert_eq!(notice.title, tr(Lang::En, "task_output_missing_title"));
        assert_eq!(notice.body, tf(Lang::En, "task_output_missing_body", &[("path", &missing_dir)]));
        assert!(!out_missing.exists(), "opening a folder never creates it as a side effect");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn enqueue_freezes_a_snapshot_and_clears_the_draft_for_each_task() {
        let mut app = test_app();
        let a = push_draft(&mut app, "H:/src/a.mp4");
        let trim = FrameRange::from_times(0, 9, 0.0, 0.4).unwrap();
        app.extras.insert(a, TaskExtras { trim: Some(trim), ..Default::default() });
        app.quality = Quality::High;
        app.enqueue_draft_task();

        assert!(app.queue.is_empty());
        assert!(app.extras.is_empty());
        assert_eq!(app.tasks.len(), 1);
        let first = app.tasks.tasks()[0].clone();
        assert_eq!(first.params.quality, Quality::High);
        assert_eq!(first.params.template.id, "h264-mp4");
        assert_eq!(first.params.output_dir, clean_path("H:/anque-task-tests/out"));
        assert_eq!(first.inputs[0].extras.trim, Some(trim));
        assert!(first.checked);
        assert_eq!(app.task_enter.map(|(id, _)| id), Some(first.id));
        // The sidebar stays a draft. Changing it does not mutate task 1.
        app.queue.push(FileItem::from_path(99, "H:/src/b.mp4".to_string()));
        app.quality = Quality::Low;
        app.template = template_by_id("h264-mkv").unwrap();
        app.enqueue_draft_task();

        assert!(app.queue.is_empty());
        assert_eq!(app.tasks.len(), 2);
        let tasks = app.tasks.tasks();
        assert_eq!(tasks[0].params.quality, Quality::High);
        assert_eq!(tasks[0].params.template.id, "h264-mp4");
        assert_eq!(tasks[0].inputs[0].path, "H:/src/a.mp4");
        assert_eq!(tasks[1].params.quality, Quality::Low);
        assert_eq!(tasks[1].params.template.id, "h264-mkv");
        assert_ne!(tasks[0].id, tasks[1].id);
        assert!(tasks[0].inputs[0].id != tasks[1].inputs[0].id, "input ids are globally unique");
    }

    #[test]
    fn snapshot_edit_uses_a_stashed_working_copy_and_restores_the_draft_on_update_and_cancel() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/a.mp4");
        app.quality = Quality::High;
        app.enqueue_draft_task();
        push_draft(&mut app, "H:/src/b.mp4");
        app.quality = Quality::Low;
        app.enqueue_draft_task();
        let first_id = app.tasks.tasks()[0].id;
        let second_id = app.tasks.tasks()[1].id;

        // Un-enqueued dirty draft that must survive the snapshot edit intact.
        let c = push_draft(&mut app, "H:/src/c.mp4");
        let draft_trim = FrameRange::from_times(0, 4, 0.0, 0.2).unwrap();
        app.extras.insert(c, TaskExtras { trim: Some(draft_trim), ..Default::default() });
        app.quality = Quality::Medium;
        app.template = template_by_id("h264-mp4").unwrap();

        app.enter_task_edit(first_id);
        assert_eq!(app.editing.as_ref().map(|e| e.task_id), Some(first_id));
        assert!(!app.edit_is_dirty());
        assert_eq!(app.queue.len(), 1);
        assert_eq!(app.queue[0].path, "H:/src/a.mp4");
        assert_eq!(app.quality, Quality::High);
        assert!(app.extras.get(&app.queue[0].id).and_then(|e| e.trim).is_none());

        // Edit the working copy: params, extras and inputs.
        app.quality = Quality::Low;
        app.selected_backend = Some("h264_cpu");
        let a = app.queue[0].id;
        app.extras.entry(a).or_default().trim = Some(FrameRange::from_times(0, 9, 0.0, 0.4).unwrap());
        push_draft(&mut app, "H:/src/d.mp4");
        assert!(app.edit_is_dirty());
        // Sealed tasks are untouched while the working copy changes.
        assert_eq!(app.tasks.get(first_id).unwrap().params.quality, Quality::High);
        assert_eq!(app.tasks.get(first_id).unwrap().inputs.len(), 1);

        app.update_task_snapshot();
        assert!(app.editing.is_none());
        let updated = app.tasks.get(first_id).unwrap();
        assert_eq!(updated.params.quality, Quality::Low);
        assert_eq!(updated.inputs.len(), 2);
        assert_eq!(updated.inputs[1].path, "H:/src/d.mp4");
        assert!(updated.inputs[0].extras.trim.is_some());
        assert_eq!(app.tasks.get(second_id).unwrap().params.quality, Quality::Low);
        // Draft is restored exactly: queue, extras and sidebar values.
        assert_eq!(app.queue.len(), 1);
        assert_eq!(app.queue[0].path, "H:/src/c.mp4");
        assert_eq!(app.extras.get(&c).and_then(|e| e.trim), Some(draft_trim));
        assert_eq!(app.quality, Quality::Medium);
        assert_eq!(app.template.id, "h264-mp4");
        assert_eq!(app.output_text, "H:/anque-task-tests/out");

        // Dirty cancel asks first and leaves both the task and the working
        // copy alone until confirmed; confirming restores the draft.
        app.enter_task_edit(second_id);
        app.quality = Quality::High;
        push_draft(&mut app, "H:/src/e.mp4");
        app.cancel_task_edit();
        assert!(app.discard_edit_dialog);
        assert!(app.editing.is_some());
        app.finish_cancel_task_edit();
        assert!(app.editing.is_none());
        assert!(!app.discard_edit_dialog);
        assert_eq!(app.tasks.get(second_id).unwrap().params.quality, Quality::Low);
        assert_eq!(app.queue.len(), 1);
        assert_eq!(app.queue[0].path, "H:/src/c.mp4");
        assert_eq!(app.quality, Quality::Medium);
    }

    #[test]
    fn editing_an_interrupted_snapshot_resets_the_whole_task_and_clears_partial_progress() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/a.mp4");
        push_draft(&mut app, "H:/src/b.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        let first_input = app.tasks.tasks()[0].inputs[0].id;
        // Simulate a stopped run where the first of two files was published.
        app.tasks.set_state(id, TaskState::Running);
        app.tasks.mark_interrupted(id, vec![first_input]);
        assert_eq!(app.tasks.pending_inputs(id).len(), 1);
        assert!(app.tasks.get(id).unwrap().state.is_interrupted());

        app.enter_task_edit(id);
        let untouched = app.queue.len();
        // The editor shows every input of the interrupted task, not just the remainder.
        assert_eq!(untouched, 2);
        app.cancel_task_edit();
        assert!(app.editing.is_none());
        assert!(app.tasks.get(id).unwrap().state.is_interrupted(), "cancel keeps partial progress");

        app.enter_task_edit(id);
        app.quality = Quality::High;
        app.update_task_snapshot();
        let refreshed = app.tasks.get(id).unwrap();
        assert_eq!(refreshed.state, TaskState::Queued);
        assert!(refreshed.state.completed_inputs().is_empty());
        assert_eq!(app.tasks.pending_inputs(id).len(), 2);
        assert_eq!(refreshed.params.quality, Quality::High);
        assert!(app.queue.is_empty(), "draft after update is the restored empty draft");
    }

    #[test]
    fn fresh_workspace_expands_only_the_draft_and_enqueue_expands_the_queue() {
        let mut app = test_app();
        assert!(!app.draft_collapsed, "a fresh launch opens the draft");
        assert!(app.tasks_collapsed, "a fresh launch keeps the empty task queue folded");
        let ctx = egui::Context::default();

        app.apply_action(Action::ToggleDraftCollapsed, &ctx);
        assert!(app.draft_collapsed, "the draft header can fold the draft list");
        app.apply_action(Action::ToggleDraftCollapsed, &ctx);
        assert!(!app.draft_collapsed);

        push_draft(&mut app, "H:/src/a.mp4");
        app.enqueue_draft_task();
        assert!(!app.tasks_collapsed, "adding a task unfolds the task queue");
        assert_eq!(app.tasks.len(), 1);

        app.apply_action(Action::ToggleTasksCollapsed, &ctx);
        assert!(app.tasks_collapsed, "the task queue header can fold the queue");
        app.apply_action(Action::ToggleTasksCollapsed, &ctx);
        assert!(!app.tasks_collapsed);
    }

    #[test]
    fn untouched_snapshot_edits_follow_the_next_task_while_modified_ones_stay_put() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/a.mp4");
        app.quality = Quality::High;
        app.enqueue_draft_task();
        push_draft(&mut app, "H:/src/b.mp4");
        app.quality = Quality::Low;
        app.enqueue_draft_task();
        let first = app.tasks.tasks()[0].id;
        let second = app.tasks.tasks()[1].id;

        // A real, unfinished draft must be preserved by reference while the
        // clean snapshot is inspected and when the inspection moves on.
        let c = push_draft(&mut app, "H:/src/c.mp4");
        let draft_trim = FrameRange::from_times(0, 4, 0.0, 0.2).unwrap();
        app.extras.entry(c).or_default().trim = Some(draft_trim);
        app.quality = Quality::Medium;

        app.enter_task_edit(first);
        assert_eq!(app.editing.as_ref().map(|e| e.task_id), Some(first));
        assert!(!app.edit_is_dirty());
        // Unchanged inspection: explicitly opening task 2 for editing moves
        // straight there with no cancel step, no discard prompt, and no notice
        // stacked on the editor.
        app.enter_task_edit(second);
        assert_eq!(app.editing.as_ref().map(|e| e.task_id), Some(second));
        assert!(!app.edit_is_dirty());
        assert!(!app.discard_edit_dialog);
        assert!(app.notice.is_none());
        assert_eq!(app.quality, Quality::Low);
        assert_eq!(app.queue.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["H:/src/b.mp4"]);
        assert!(app.extras.get(&app.queue[0].id).and_then(|e| e.trim).is_none());
        assert_eq!(app.editing.as_ref().unwrap().original.inputs[0].path, "H:/src/b.mp4");
        // Re-selecting the already active snapshot is still a no-op.
        app.enter_task_edit(second);
        assert_eq!(app.editing.as_ref().map(|e| e.task_id), Some(second));

        // Cancelling the still-clean session restores the original draft, not
        // task 1's inputs. Marking clean cancellation must not ask to discard.
        app.cancel_task_edit();
        assert!(app.editing.is_none());
        assert!(!app.discard_edit_dialog);
        assert_eq!(app.quality, Quality::Medium);
        assert_eq!(app.queue.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["H:/src/c.mp4"]);
        assert_eq!(app.extras.get(&c).and_then(|e| e.trim), Some(draft_trim));

        // Entering across tasks, then editing, makes the session dirty.
        app.enter_task_edit(first);
        app.enter_task_edit(second);
        app.quality = Quality::High;
        let d = push_draft(&mut app, "H:/src/d.mp4");
        assert!(app.edit_is_dirty());
        app.enter_task_edit(first);
        assert_eq!(app.editing.as_ref().map(|e| e.task_id), Some(second), "a dirty edit keeps its editor");
        assert!(app.notice.is_none(), "blocked switching adds no banner");
        assert_eq!(app.quality, Quality::High);
        assert_eq!(app.queue.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["H:/src/b.mp4", "H:/src/d.mp4"]);
        assert_eq!(app.tasks.get(first).unwrap().params.quality, Quality::High, "the other snapshot is untouched");
        assert_eq!(app.tasks.get(second).unwrap().params.quality, Quality::Low, "dirty work is not saved implicitly");
        assert_eq!(app.tasks.get(second).unwrap().inputs.len(), 1);

        // Confirmed discard returns to the untouched draft queued before any
        // snapshot inspection; task 2 never absorbed task 1's inputs.
        app.cancel_task_edit();
        assert!(app.discard_edit_dialog);
        app.finish_cancel_task_edit();
        assert!(app.editing.is_none());
        assert_eq!(app.quality, Quality::Medium);
        assert_eq!(app.queue.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["H:/src/c.mp4"]);
        assert_eq!(app.extras.get(&c).and_then(|e| e.trim), Some(draft_trim));
        assert!(app.extras.get(&d).is_none());
        assert_eq!(app.tasks.get(second).unwrap().params.quality, Quality::Low);
        assert_eq!(app.tasks.get(second).unwrap().inputs.len(), 1);
    }

    #[test]
    fn long_first_filename_elides_before_the_intact_extra_file_count() {
        let app = test_app();
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx, Lang::Zh);
        theme::install_style(&ctx, ThemeKind::Light);
        let mut exercised = false;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("task-name-fit-test")));
            let name_font = theme::font_semibold(theme::scale::BODY);
            let extra_font = theme::font(theme::scale::CAPTION);
            let gap = 7.0f32;
            let long_first = "001-第1话 工作日①-4K 超清 HEVC-这是一个特别特别长而且包含中英文与数字 mixed Latin characters 的文件名.mp4";
            let extra = "与额外 153 个文件";
            let full_w = painter.layout_no_wrap(long_first.to_string(), name_font.clone(), Color32::WHITE).size().x;
            // Include the narrowest supported layouts down to 280 px of name
            // column; the count is never the part that gives way.
            for name_w in [520.0f32, 420.0, 360.0, 320.0, 280.0] {
                assert!(name_w < full_w, "fixture must be longer than the column");
                let fit = app.fit_task_name(&painter, long_first, extra, &name_font, &extra_font, gap, name_w);
                assert!(fit.first.ends_with('…'), "a long first filename shortens with an ellipsis: {:?}", fit.first);
                assert!(fit.first.chars().count() > 1);
                assert!(fit.first_w > 0.0);
                let measured = painter.layout_no_wrap(fit.first.clone(), name_font.clone(), Color32::WHITE).size().x;
                assert!((measured - fit.first_w).abs() < 0.01, "reserved first-name width matches the drawn ellipsized text");
                let extra_drawn = painter.layout_no_wrap(extra.to_string(), extra_font.clone(), Color32::WHITE).size().x;
                assert!((extra_drawn - fit.extra_w).abs() < 0.01, "the full extra-file phrase is reserved verbatim");
                let used = fit.first_w + gap + extra_drawn;
                assert!(used <= name_w + 0.01, "name column {name_w}: first {} + gap + count {} = {used} overflows", fit.first_w, extra_drawn);
            }
            // Short names are untouched and still sit beside the same count.
            let fit = app.fit_task_name(&painter, "a.mp4", extra, &name_font, &extra_font, gap, 520.0);
            assert_eq!(fit.first, "a.mp4");
            assert_eq!(fit.extra_w, painter.layout_no_wrap(extra.to_string(), extra_font.clone(), Color32::WHITE).size().x);
            // With no room even for a filename ellipsis, the complete count
            // stays at the left edge instead of overlapping a cut-off name.
            let just_room_for_count = fit.extra_w + gap + 1.0;
            let fit = app.fit_task_name(&painter, long_first, extra, &name_font, &extra_font, gap, just_room_for_count);
            assert!(fit.first.is_empty());
            assert_eq!(fit.first_w, 0.0);
            assert_eq!(fit.extra_w, painter.layout_no_wrap(extra.to_string(), extra_font.clone(), Color32::WHITE).size().x);
            exercised = true;
        });
        // Headless pass: no painter backend consumes the font-atlas upload.
        output.textures_delta.clear();
        assert!(exercised, "egui pass ran");
    }

    #[test]
    fn multi_file_tasks_name_the_first_file_and_count_only_the_extra_files() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/only.mp4");
        app.enqueue_draft_task();
        let single = &app.tasks.tasks()[0];
        assert_eq!(ConverterApp::task_display_parts(single, Lang::Zh), ("only.mp4".to_string(), None));
        assert_eq!(ConverterApp::task_display_name(single, Lang::Zh), "only.mp4");

        // 154 inputs = 1 first file + 153 extra files.
        let first = "001-第1话 工作日①-4K 超清 HEVC.mp4";
        push_draft(&mut app, &format!("H:/src/{first}"));
        for i in 1..154 {
            push_draft(&mut app, &format!("H:/src/episode-{i:03}.mp4"));
        }
        app.enqueue_draft_task();
        let many = &app.tasks.tasks()[1];
        assert_eq!(many.inputs.len(), 154);
        assert_eq!(ConverterApp::task_display_parts(many, Lang::Zh), (first.to_string(), Some("与额外 153 个文件".to_string())));
        assert_eq!(ConverterApp::task_display_name(many, Lang::Zh), format!("{first} 与额外 153 个文件"));
        assert_eq!(ConverterApp::task_display_parts(many, Lang::En).1.as_deref(), Some("and 153 more file(s)"));
        assert_eq!(ConverterApp::task_display_parts(many, Lang::Ja).1.as_deref(), Some("と追加 153 ファイル"));

        // Two inputs means exactly one extra file, not two.
        push_draft(&mut app, "H:/src/first.mkv");
        push_draft(&mut app, "H:/src/second.mkv");
        app.enqueue_draft_task();
        let pair = &app.tasks.tasks()[2];
        assert_eq!(ConverterApp::task_display_parts(pair, Lang::Zh), ("first.mkv".to_string(), Some("与额外 1 个文件".to_string())));
    }

    #[test]
    fn error_details_only_open_for_a_real_failed_file() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/a.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        let ctx = egui::Context::default();

        app.apply_action(Action::ToggleTaskError(id), &ctx);
        assert_eq!(app.task_error_open, None, "a healthy queued task has nothing to open");
        assert!(app.task_failed_file(id).is_none());

        app.tasks.set_state(id, TaskState::Running);
        let mut bad = FileItem::from_path(777, "H:/src/bad.mp4".to_string());
        bad.status = RowStatus::Failed { detail: "encoder failed".into(), reason: Some(FailureReason::Unknown) };
        app.active_items = vec![bad];
        assert!(app.task_failed_file(id).is_some());
        app.apply_action(Action::ToggleTaskError(id), &ctx);
        assert_eq!(app.task_error_open, Some(id));
        app.apply_action(Action::ToggleTaskError(id), &ctx);
        assert_eq!(app.task_error_open, None);
    }

    #[test]
    fn changing_chime_volume_previews_exactly_once_at_the_new_level() {
        let mut app = test_app();
        app.play_sound_preview = record_sound_preview;
        VOLUME_PREVIEWS.lock().unwrap().clear();
        assert_eq!(app.notify_volume, 75, "default volume before any choice");
        assert!(volume_previews().is_empty(), "launch/default never plays a preview");

        // Each real change previews once at exactly that volume, even with
        // the success-notification master switch off.
        app.notify_on_success = false;
        for (percent, expected) in [(35u8, vec![35u8]), (50, vec![35, 50]), (100, vec![35, 50, 100]), (75, vec![35, 50, 100, 75])] {
            assert!(app.set_notify_volume(percent, false));
            assert_eq!(app.notify_volume, percent);
            assert_eq!(volume_previews(), expected, "one preview at the newly selected {percent}%");
        }
        // Clicking the already-active level or an invalid value is not an adjustment.
        assert!(!app.set_notify_volume(75, false));
        for invalid in [0u8, 25, 60, 101, 255] {
            assert!(!app.set_notify_volume(invalid, false));
            assert_eq!(app.notify_volume, 75, "invalid level is ignored");
        }
        assert_eq!(volume_previews(), vec![35, 50, 100, 75], "no duplicate preview on same or invalid selection");
        VOLUME_PREVIEWS.lock().unwrap().clear();
    }

    #[test]
    fn success_notification_is_on_by_default_fires_once_per_successful_task_and_respects_opt_out() {
        let mut app = test_app();
        app.notify_success = record_success_notice;
        SUCCESS_NOTICES.lock().unwrap().clear();
        assert!(app.notify_on_success, "fresh installs notify on task success by default");
        assert_eq!(app.notify_volume, 75, "fresh installs default the completion chime to 75%");
        assert_eq!(app.settings_dialog, false);
        let ctx = egui::Context::default();
        app.apply_action(Action::ShowSettings, &ctx);
        assert!(app.settings_dialog && had_modal_overlay(&app), "settings opens as a modal");
        app.apply_action(Action::CloseSettings, &ctx);
        assert!(!app.settings_dialog && !had_modal_overlay(&app));

        // One task containing two files that both publish => exactly one
        // notification for the task, reporting the successful file count.
        push_draft(&mut app, "H:/src/notice-a.mp4");
        push_draft(&mut app, "H:/src/notice-b.mp4");
        app.enqueue_draft_task();
        let first = app.tasks.tasks()[0].id;
        let inputs: Vec<u64> = app.tasks.tasks()[0].inputs.iter().map(|i| i.id).collect();
        app.active_items = inputs
            .iter()
            .map(|id| {
                let mut f = FileItem::from_path(*id, format!("H:/src/notice-{id}.mp4"));
                f.status = RowStatus::Done { final_path: format!("H:/out/notice-{id}.mp4") };
                f
            })
            .collect();
        app.archive_active_task(first, false);
        let notices = success_notices();
        assert_eq!(notices.len(), 1, "one notice per successful task, not per output file");
        assert_eq!(notices[0].0, "Conversion complete");
        assert!(notices[0].1.contains("2 file(s)"), "body reports both published files: {}", notices[0].1);
        assert_eq!(notices[0].2, 75, "the default 75% volume is forwarded to the sound sink");
        assert_eq!(app.tasks.get(first).unwrap().state, TaskState::Completed { done: 2, failed: 0 });

        // Preference off: a successful task still completes normally but is silent.
        app.notify_on_success = false;
        push_draft(&mut app, "H:/src/notice-c.mp4");
        app.enqueue_draft_task();
        let second = app.tasks.tasks().last().unwrap().id;
        let input = app.tasks.tasks().last().unwrap().inputs[0].id;
        let mut ok = FileItem::from_path(input, "H:/src/notice-c.mp4".to_string());
        ok.status = RowStatus::Done { final_path: "H:/out/notice-c.mp4".into() };
        app.active_items = vec![ok];
        app.archive_active_task(second, false);
        assert_eq!(success_notices().len(), 1, "turning the switch off silences success notifications");
        assert_eq!(app.tasks.get(second).unwrap().state, TaskState::Completed { done: 1, failed: 0 });

        // Even with notifications enabled again, partial failure, total
        // failure and a user stop are not "task succeeded" events.
        app.notify_on_success = true;
        for (suffix, states, stopped) in [
            ("partial", vec![true, false], false),
            ("failed", vec![false], false),
            ("stopped", vec![true], true),
        ] {
            push_draft(&mut app, &format!("H:/src/notice-{suffix}-a.mp4"));
            if states.len() == 2 {
                push_draft(&mut app, &format!("H:/src/notice-{suffix}-b.mp4"));
            }
            app.enqueue_draft_task();
            let task = app.tasks.tasks().last().unwrap();
            let id = task.id;
            let ids: Vec<u64> = task.inputs.iter().map(|i| i.id).collect();
            app.active_items = ids
                .iter()
                .zip(states.iter())
                .map(|(input, good)| {
                    let mut f = FileItem::from_path(*input, format!("H:/src/{suffix}.mp4"));
                    f.status = if *good {
                        RowStatus::Done { final_path: format!("H:/out/{suffix}.mp4") }
                    } else {
                        RowStatus::Failed { detail: "simulated failure".into(), reason: None }
                    };
                    f
                })
                .collect();
            if stopped {
                app.tasks.set_state(id, TaskState::Running);
            }
            app.archive_active_task(id, stopped);
            assert_eq!(success_notices().len(), 1, "{suffix} completion must not play the success notice/sound");
        }
        SUCCESS_NOTICES.lock().unwrap().clear();
    }

    #[test]
    fn finished_task_is_marked_completed_in_its_own_queue_slot() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/a.mp4");
        push_draft(&mut app, "H:/src/b.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        let input_ids: Vec<u64> = app.tasks.tasks()[0].inputs.iter().map(|i| i.id).collect();
        app.tasks.set_state(id, TaskState::Running);
        let mut ok = FileItem::from_path(input_ids[0], "H:/src/a.mp4".to_string());
        ok.status = RowStatus::Done { final_path: "H:/out/a.mp4".to_string() };
        let mut bad = FileItem::from_path(input_ids[1], "H:/src/b.mp4".to_string());
        bad.status = RowStatus::Failed { detail: "encoder failed".into(), reason: Some(FailureReason::EncoderFailed) };
        app.active_items = vec![ok, bad];

        app.archive_active_task(id, false);
        assert_eq!(app.tasks.len(), 1, "the finished task keeps its slot in the queue");
        assert_eq!(app.tasks.tasks()[0].id, id);
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Completed { done: 1, failed: 1 });
        assert!(app.active_items.is_empty());
        assert_eq!(app.task_results.get(&id).map(Vec::len), Some(2));
        assert_eq!(app.task_failed_count(id, false), 1);
        assert!(matches!(app.task_failed_file(id).unwrap().status, RowStatus::Failed { .. }));
        assert_eq!(app.tasks.checked_count(), 0, "completed work is no longer selectable for another Start");
        assert!(!app.tasks.has_checked_runnable());
        assert!(app.tasks.next_runnable().is_none(), "a later Start must not run the finished task again");

        // Its stored failure remains expandable in place, with no ledger involved.
        let ctx = egui::Context::default();
        app.apply_action(Action::ToggleTaskError(id), &ctx);
        assert_eq!(app.task_error_open, Some(id));
        app.apply_action(Action::ToggleTaskError(id), &ctx);
        assert_eq!(app.task_error_open, None);

        // A new task runs alone; the completed card stays where it was.
        let c = push_draft(&mut app, "H:/src/c.mp4");
        app.enqueue_draft_task();
        let second = app.tasks.tasks()[1].id;
        assert_eq!(app.tasks.tasks().iter().map(|t| t.id).collect::<Vec<_>>(), vec![id, second]);
        assert_eq!(app.tasks.next_runnable().unwrap().id, second);
        assert_eq!(app.tasks.checked_count(), 1);
        let _ = c;

        // Editing the finished snapshot explicitly requeues the whole task for a rerun.
        app.enter_task_edit(id);
        assert_eq!(app.editing.as_ref().map(|e| e.task_id), Some(id));
        app.quality = Quality::High;
        app.update_task_snapshot();
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Queued);
        assert!(app.task_results.get(&id).is_none(), "old outcomes never leak into the rerun");
        assert_eq!(app.tasks.next_runnable().unwrap().id, id);
    }

    #[test]
    fn stopped_partial_results_are_kept_and_merged_when_the_task_finishes_later() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/a.mp4");
        push_draft(&mut app, "H:/src/b.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        let input_ids: Vec<u64> = app.tasks.tasks()[0].inputs.iter().map(|i| i.id).collect();

        // First portion: B (second in input order) finishes before Stop; A is unfinished.
        app.tasks.set_state(id, TaskState::Running);
        let mut b = FileItem::from_path(input_ids[1], "H:/src/b.mp4".to_string());
        b.status = RowStatus::Done { final_path: "H:/out/b.mp4".to_string() };
        let a_pending = FileItem::from_path(input_ids[0], "H:/src/a.mp4".to_string());
        app.active_items = vec![a_pending, b];
        app.archive_active_task(id, true);
        assert_eq!(app.tasks.tasks()[0].id, id, "an interrupted task stays in place");
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Interrupted { completed_inputs: vec![input_ids[1]] });
        assert_eq!(app.task_results.get(&id).map(|v| v.len()), Some(1), "only the finished portion is recorded");
        assert_eq!(app.tasks.pending_inputs(id).iter().map(|i| i.id).collect::<Vec<_>>(), vec![input_ids[0]]);
        assert_eq!(app.tasks.checked_count(), 1, "the interrupted task still belongs to the next Start");

        // Resume runs only A; finishing merges both portions and marks the card completed.
        app.tasks.set_state(id, TaskState::Running);
        let mut a = FileItem::from_path(input_ids[0], "H:/src/a.mp4".to_string());
        a.status = RowStatus::Done { final_path: "H:/out/a.mp4".to_string() };
        app.active_items = vec![a];
        app.archive_active_task(id, false);
        assert_eq!(app.tasks.tasks()[0].id, id);
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Completed { done: 2, failed: 0 });
        let stored = app.task_results.get(&id).unwrap();
        let paths: Vec<&str> = stored.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["H:/src/a.mp4", "H:/src/b.mp4"], "merged outcomes follow the task input order");
        assert!(app.tasks.next_runnable().is_none());
        assert_eq!(app.task_failed_count(id, false), 0);
    }

    #[test]
    fn control_state_animation_transitions_smoothly_instead_of_jumping() {
        let p = TaskParams {
            template: template_by_id("h264-mp4").unwrap(),
            backend_key: "h264_cpu".to_string(),
            quality: Quality::High,
            target_size_mib: None,
            merge_sequence: false,
            prores_profile: ProResProfile::DEFAULT,
            resolution: Resolution::Source,
            file_name_mode: FileNameMode::Original,
            custom_name: String::new(),
            output_dir: "H:/out".to_string(),
            output_content: OutputContent::AudioOnly,
            audio_format: AudioFormat::M4a,
            remux_only: false,
            loudness: false,
            copy_video_stream: true,
        }
        .normalized();
        let cs = p.control_state();
        let mut anim = ControlAnim::new(true);
        anim.approach(&cs, 1.0 / 60.0);
        assert!(!anim.settled(&cs), "one frame must not snap to the target");
        assert!(anim.video_encoder < 1.0 && anim.video_encoder > 0.38);
        for _ in 0..40 {
            anim.approach(&cs, 1.0 / 60.0);
        }
        assert!(anim.settled(&cs), "the ~200 ms transition converges quickly");
    }

    #[test]
    fn sliding_thumbs_snap_only_on_first_sight_and_ease_between_cells() {
        let mut slide = SlideAnim::default();
        let first = [3.0, 3.0, 100.0, 26.0];
        let target = [203.0, 29.0, 100.0, 26.0];
        assert!(slide.approach(first, 1.0 / 60.0), "an untouched control has no startup animation");
        assert_eq!(slide.rect, first);
        assert!(!slide.approach(target, 1.0 / 60.0), "changing selection starts an eased move");
        assert!(slide.rect[0] > first[0] && slide.rect[0] < target[0], "the thumb is between cells, not teleported");
        assert!(slide.moving);
        let mut remaining = 0;
        while !slide.approach(target, 1.0 / 60.0) {
            remaining += 1;
            assert!(remaining < 120, "the slide must converge");
        }
        assert_eq!(slide.rect, target, "it lands exactly on the measured cell");
        assert!(!slide.moving);
        // About 12 frames to 95%: visibly a slide, never a sluggish multi-second drift.
        assert!((12..45).contains(&remaining), "unexpected settling time: {remaining} frames");
    }

    #[test]
    fn failure_badge_shakes_once_and_decays_to_rest() {
        assert_eq!(failure_shake_dx(0.0), 0.0);
        assert_eq!(failure_shake_dx(-0.1), 0.0);
        assert_eq!(failure_shake_dx(ERROR_SHAKE_SECS), 0.0);
        assert_eq!(failure_shake_dx(1.0), 0.0);
        assert!(failure_shake_dx(0.035) > 1.5, "first swing is visible");
        assert!(failure_shake_dx(0.105) < -0.8, "it swings back the other way");
        let peak = (1..420).map(|ms| failure_shake_dx(ms as f32 / 1000.0).abs()).fold(0.0f32, f32::max);
        assert!(peak <= 3.0 + 1e-4, "stays a light nudge");
        assert!(failure_shake_dx(0.38).abs() < 0.12, "the last swing has faded out");
    }

    #[test]
    fn task_card_summary_names_quality_resolution_and_file_name_policy() {
        let mut app = test_app();
        assert_eq!(app.audio_format, AudioFormat::Mp3, "a fresh draft's audio extraction format is MP3");
        app.availability = ALL_BACKENDS
            .iter()
            .map(|b| (b.key, if b.key == "h264_intel" { ProbeState::Available } else { ProbeState::Unavailable }))
            .collect();
        app.selected_backend = Some("h264_intel");
        app.lang = Lang::Zh;
        app.quality = Quality::Medium;
        app.resolution = Resolution::Source;
        app.file_name_mode = FileNameMode::Original;
        push_draft(&mut app, "H:/src/a.mp4");
        app.enqueue_draft_task();
        let first = app.tasks.tasks()[0].params.clone();
        assert_eq!(
            app.task_summary(&first),
            "Intel iGPU (QSV) · H.264 MP4 · 质量中 · 分辨率跟随源文件 · 保持原文件名"
        );
        app.lang = Lang::En;
        assert_eq!(
            app.task_summary(&first),
            "Intel iGPU (QSV) · H.264 MP4 · Quality: Medium · Resolution: follows source · File name: keep original"
        );

        app.lang = Lang::Zh;
        app.quality = Quality::High;
        app.resolution = Resolution::Fhd1080;
        app.file_name_mode = FileNameMode::RandomSuffix;
        push_draft(&mut app, "H:/src/b.mp4");
        app.enqueue_draft_task();
        let upscaled_names = app.tasks.tasks()[1].params.clone();
        assert_eq!(
            app.task_summary(&upscaled_names),
            "Intel iGPU (QSV) · H.264 MP4 · 质量高 · 分辨率1080P · 文件名加4位字母随机后缀"
        );

        app.output_content = OutputContent::AudioOnly;
        app.audio_format = AudioFormat::Flac;
        app.file_name_mode = FileNameMode::Original;
        push_draft(&mut app, "H:/src/c.flac");
        app.enqueue_draft_task();
        let audio = app.tasks.tasks()[2].params.clone();
        assert_eq!(app.task_summary(&audio), "FLAC · 保持原文件名", "audio-only shows no quality tier");
        app.output_content = OutputContent::AudioOnly;
        app.audio_format = AudioFormat::Mp3;
        app.file_name_mode = FileNameMode::Original;
        push_draft(&mut app, "H:/src/d.mp3");
        app.enqueue_draft_task();
        let audio = app.tasks.tasks()[3].params.clone();
        assert_eq!(app.task_summary(&audio), "MP3 · 保持原文件名");
        app.lang = Lang::En;
        assert_eq!(app.task_summary(&audio), "MP3 · File name: keep original");
    }

    #[test]
    fn separate_defaults_to_fast_video_copy_with_mp3_audio_and_remembers_the_disabled_choice() {
        let mut app = test_app();
        assert!(app.copy_video_stream, "a fresh draft opens with the fast path on");
        assert_eq!(app.audio_format, AudioFormat::Mp3, "audio stays on its default MP3 sidecar");
        app.quality = Quality::High;
        app.resolution = Resolution::Fhd1080;
        app.prores_profile = ProResProfile::Proxy;
        app.output_content = OutputContent::Separate;
        app.lang = Lang::Zh;

        let on = app.now_params();
        assert!(on.copies_video_stream() && !on.uses_video_encoder());
        let cs = on.control_state();
        assert!(cs.copy_video_switch && cs.audio_format && cs.loudness && cs.file_name_mode && cs.output_dir);
        assert!(!cs.video_encoder && !cs.quality && !cs.resolution, "all picture encoding choices are disabled while ON");
        assert_eq!(
            app.task_summary(&on),
            "视频流直拷（高速） · MP4 · 独立音轨 MP3 · 保持原文件名",
            "copy snapshots never advertise an encoder, grade, profile or target resolution"
        );
        app.lang = Lang::En;
        assert_eq!(
            app.task_summary(&on),
            "Video: stream copy (fast) · MP4 · Independent audio: MP3 · File name: keep original"
        );
        app.lang = Lang::Ja;
        assert!(app.task_summary(&on).contains("ストリームコピー（高速）") && app.task_summary(&on).contains("独立音声: MP3"));

        push_draft(&mut app, "H:/src/copy.mp4");
        app.enqueue_draft_task();
        let frozen_on = app.tasks.tasks()[0].params.clone();
        assert!(frozen_on.copy_video_stream && frozen_on.copies_video_stream());
        assert_eq!(frozen_on.audio_format, AudioFormat::Mp3);
        assert!(!frozen_on.uses_video_encoder());
        assert_eq!(frozen_on.backend_key, "h264_cpu", "the chosen backend is remembered for a later OFF edit but ignored by copy execution");

        // Turning the switch off exposes the preserved choices again and the
        // next snapshot takes the real encoder path.
        app.copy_video_stream = false;
        let off = app.now_params();
        assert!(!off.copies_video_stream() && off.uses_video_encoder());
        let cs = off.control_state();
        assert!(cs.copy_video_switch && cs.video_encoder && cs.quality && cs.resolution && cs.audio_format && cs.loudness);
        assert_eq!(off.quality, Quality::High);
        assert_eq!(off.resolution, Resolution::Fhd1080);
        assert_eq!(off.prores_profile, ProResProfile::Proxy);
        assert_eq!(off.audio_format, AudioFormat::Mp3, "toggling video copy leaves audio choices alone");
        app.lang = Lang::Zh;
        let off_summary = app.task_summary(&off);
        assert!(off_summary.contains("CPU (libx264)") && off_summary.contains("质量高") && off_summary.contains("分辨率1080P"), "{off_summary}");
        assert!(!off_summary.contains("视频流直拷"), "{off_summary}");

        push_draft(&mut app, "H:/src/encode.mp4");
        app.enqueue_draft_task();
        let frozen_off = app.tasks.tasks()[1].params.clone();
        assert!(!frozen_off.copy_video_stream && frozen_off.uses_video_encoder());
        assert!(frozen_on.copy_video_stream, "the earlier fast snapshot is immutable");
    }

    #[test]
    fn fast_copy_snapshot_edit_round_trips_the_switch_and_cancel_restores_the_draft() {
        let mut app = test_app();
        app.output_content = OutputContent::Separate;
        push_draft(&mut app, "H:/src/a.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        assert!(app.copy_video_stream, "enqueue does not mutate the draft choice");
        app.copy_video_stream = false; // draft now prefers encoding while the sealed task still copies
        assert!(app.tasks.get(id).unwrap().params.copies_video_stream());

        app.enter_task_edit(id);
        assert!(app.copy_video_stream, "editor loads the frozen fast choice");
        app.copy_video_stream = false;
        assert!(app.edit_is_dirty());
        app.update_task_snapshot();
        assert!(!app.tasks.get(id).unwrap().params.copy_video_stream);
        assert!(app.tasks.get(id).unwrap().params.uses_video_encoder());
        assert!(!app.copy_video_stream, "draft preference restored after the update");

        app.enter_task_edit(id);
        app.copy_video_stream = true;
        assert!(app.edit_is_dirty());
        app.cancel_task_edit();
        app.finish_cancel_task_edit();
        assert!(!app.tasks.get(id).unwrap().params.copy_video_stream, "cancel discards the snapshot edit");
        assert!(!app.copy_video_stream, "cancel restores the prior draft choice");
    }

    #[test]
    fn merge_is_a_live_ordered_draft_and_the_sidebar_recipe_still_responds() {
        let mut app = test_app();
        app.lang = Lang::Zh;
        app.output_content = OutputContent::Separate;
        app.copy_video_stream = true;
        app.loudness = true;
        push_draft(&mut app, "H:/src/first.mp4");
        push_draft(&mut app, "H:/src/second.mp4");

        // Choosing Merge only toggles draft mode; it does not clear files or
        // seal anything. The ordinary sidebar controls keep their full effect.
        app.select_task_kind(TaskKind::Merge);
        assert!(app.draft_merge);
        assert_eq!(app.tasks.len(), 0, "no task is enqueued by choosing the kind");
        assert_eq!(app.queue.len(), 2, "existing draft files stay in place");
        assert_eq!(app.now_params().kind(), TaskKind::Merge);
        let cs = app.now_params().control_state();
        assert!(cs.video_encoder && cs.quality && cs.resolution && cs.video_template && cs.output_dir, "{cs:?}");
        assert!(!cs.output_content && !cs.loudness && !cs.audio_format && !cs.copy_video_switch);

        app.apply_action(Action::SetQuality(Quality::High), &egui::Context::default());
        app.apply_action(Action::SetResolution(Resolution::Fhd1080), &egui::Context::default());
        app.target_size_text = "12".into();
        app.target_size_mb = Some(12);
        let tuned = app.now_params();
        assert_eq!((tuned.quality, tuned.resolution, tuned.target_size_mib), (Quality::High, Resolution::Fhd1080, Some(12)));
        assert!(tuned.merge_sequence && tuned.output_content == OutputContent::FullVideo && !tuned.remux_only && !tuned.copies_video_stream());

        // Files added after choosing Merge use the very same normal draft
        // pathway and append as the next ordered segment.
        push_draft(&mut app, "H:/src/third.mp4");
        assert_eq!(app.queue.len(), 3);

        // Reorder by stable id: extras follow their clip, selection follows the rows.
        let ids: Vec<ItemId> = app.queue.iter().map(|f| f.id).collect();
        let trim = FrameRange::from_times(5, 14, 0.2, 0.6).unwrap();
        app.extras.entry(ids[0]).or_default().trim = Some(trim);
        app.extras.entry(ids[2]).or_default().subtitles = vec!["H:/src/soft.srt".into()];
        app.selected = [0usize, 2].into_iter().collect();
        app.focus_idx = Some(2);
        app.move_draft_item(ids[2], 0);
        assert_eq!(app.queue.iter().map(|f| f.id).collect::<Vec<_>>(), vec![ids[2], ids[0], ids[1]]);
        assert_eq!(app.extras.get(&ids[0]).unwrap().trim, Some(trim), "trim stays with the moved-by-others clip");
        assert_eq!(app.selected, [0usize, 1].into_iter().collect::<HashSet<_>>());
        assert_eq!(app.focus_idx, Some(0));
        app.move_draft_item(ids[0], 2);
        assert_eq!(app.queue.iter().map(|f| f.id).collect::<Vec<_>>(), vec![ids[2], ids[1], ids[0]]);
        assert_eq!(app.extras.get(&ids[2]).unwrap().subtitles, vec!["H:/src/soft.srt".to_string()]);
        assert!(app.extras.get(&ids[0]).unwrap().burn_subtitle().is_none());
    }

    #[test]
    fn merge_draft_enqueue_requires_two_clips_and_no_soft_subtitles_then_freezes_order_and_params() {
        let mut app = test_app();
        app.select_task_kind(TaskKind::Merge);
        let a = push_draft(&mut app, "H:/src/a.mp4");
        app.enqueue_draft_task();
        assert_eq!(app.tasks.len(), 0, "one clip is not a merge");
        assert_eq!(app.merge_draft_problem(), Some("merge_need_two_hint"));
        assert!(app.notice.as_ref().unwrap().body.contains("两段") || app.notice.as_ref().unwrap().body.contains("least two"), "{:?}", app.notice);

        let b = push_draft(&mut app, "H:/src/b.mp4");
        assert_eq!(app.merge_draft_problem(), None);
        app.extras.entry(a).or_default().subtitles = vec!["H:/src/caption.srt".into()];
        app.enqueue_draft_task();
        assert_eq!(app.tasks.len(), 0, "soft tracks are blocked before sealing, not only when the worker starts");
        assert_eq!(app.merge_draft_problem(), Some("merge_soft_subs_short"));
        assert_eq!(app.queue.len(), 2, "draft survives a rejected enqueue");

        // Switching that same subtitle to burn-in makes the normal action valid.
        let entry = app.extras.get_mut(&a).unwrap();
        entry.burn_in = true;
        entry.subtitle_style = SubtitleStyle::Unified;
        app.quality = Quality::High;
        app.resolution = Resolution::Hd720;
        app.target_size_mb = Some(9);
        app.enqueue_draft_task();
        assert_eq!(app.tasks.len(), 1);
        let task = app.tasks.tasks()[0].clone();
        assert!(task.params.merge_sequence && task.params.kind() == TaskKind::Merge);
        assert_eq!((task.params.quality, task.params.resolution, task.params.target_size_mib), (Quality::High, Resolution::Hd720, Some(9)));
        assert_eq!(task.inputs.iter().map(|i| i.id).collect::<Vec<_>>(), vec![a, b], "playback order is the draft list order");
        assert!(task.inputs[0].extras.burn_subtitle().is_some());
        assert_eq!(task.inputs[0].extras.subtitle_style, SubtitleStyle::Unified);
        assert!(app.queue.is_empty() && !app.draft_merge, "the consumed merge draft resets to an ordinary fresh draft");
    }

    #[test]
    fn subtitle_panel_multi_file_drop_appends_soft_tracks_and_keeps_burn_candidates_explicit() {
        let mut app = test_app();
        app.lang = Lang::Zh;
        let dir = std::env::temp_dir().join(format!("anque-sub-multi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s1 = dir.join("movie.zh.srt");
        let s2 = dir.join("movie.en.ass");
        let s3 = dir.join("movie.ja.vtt");
        let bad = dir.join("notes.txt");
        for p in [&s1, &s2, &s3, &bad] {
            std::fs::write(p, b"fixture").unwrap();
        }
        let id = push_draft(&mut app, "H:/src/movie.mp4");
        let mut dlg = SubtitleDialog {
            item_id: id,
            path: "H:/src/movie.mp4".into(),
            name: "movie.mp4".into(),
            available: Vec::new(),
            embedded_rx: None,
            embedded: None,
            embedded_error: None,
            error: None,
            hint: None,
            subtitles: Vec::new(),
            removed_subtitles: Vec::new(),
            burn_in: false,
            subtitle_style: SubtitleStyle::Auto,
        };
        let ctx = egui::Context::default();
        // Soft mode: every supported subtitle in the drop is added and selected;
        // unsupported files are ignored with a visible count, duplicates vanish.
        let dropped = vec![
            s1.to_string_lossy().into_owned(),
            s1.to_string_lossy().into_owned(),
            s2.to_string_lossy().into_owned(),
            s3.to_string_lossy().into_owned(),
            bad.to_string_lossy().into_owned(),
        ];
        app.add_subtitle_files_to_dialog(&mut dlg, dropped.clone(), &ctx);
        assert_eq!(dlg.available.len(), 3, "{:?}", dlg.available);
        assert_eq!(dlg.subtitles.len(), 3);
        assert!(app.extras.get(&id).is_none(), "staging never writes back before Apply");
        assert_eq!(dlg.hint.as_deref(), Some("已载入并选中 3 个字幕文件。 已忽略 1 个不支持或无法读取的文件。"));
        app.add_subtitle_files_to_dialog(&mut dlg, dropped, &ctx);
        assert_eq!(dlg.subtitles.len(), 3, "repeating a drop never duplicates candidates");
        assert_eq!(dlg.available.len(), 3);

        // Burn mode renders exactly one. Dropping several files adds all to
        // the candidate list without silently replacing the current choice.
        dlg.burn_in = true;
        dlg.subtitles = vec![s1.to_string_lossy().into_owned()];
        dlg.available.clear();
        app.add_subtitle_files_to_dialog(&mut dlg, vec![s2.to_string_lossy().into_owned(), s3.to_string_lossy().into_owned()], &ctx);
        assert_eq!(dlg.available.len(), 2, "both new files become visible candidates");
        assert_eq!(dlg.subtitles, vec![s1.to_string_lossy().into_owned()], "no silent pick while multiple candidates arrive");
        assert!(dlg.hint.as_deref().unwrap().contains("2 条候选"), "{:?}", dlg.hint);
        // Dropping one specific subtitle is an explicit choice and remains allowed.
        app.add_subtitle_files_to_dialog(&mut dlg, vec![s3.to_string_lossy().into_owned()], &ctx);
        assert_eq!(dlg.subtitles, vec![s3.to_string_lossy().into_owned()]);
        assert!(dlg.hint.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fake_batch(task: &Task, fractions: Vec<f64>) -> BatchRun {
        let p = &task.params;
        BatchRun {
            id: 1,
            task_id: task.id,
            control: None,
            active_elapsed: 0.0,
            active_since: None,
            phase: BatchPhase::Running,
            backend_key: "h264_cpu",
            template: p.template,
            quality: p.quality,
            target_size_mib: p.targets_size(),
            prores_profile: p.prores_profile,
            resolution: p.resolution,
            file_name_mode: p.file_name_mode,
            output_content: p.output_content,
            audio_format: p.audio_format,
            remux_only: p.remux_only,
            copy_video_stream: p.copies_video_stream(),
            item_ids: task.inputs.iter().map(|i| i.id).collect(),
            total: fractions.len(),
            finished: 0,
            succeeded: 0,
            failed: 0,
            fractions: fractions.clone(),
            displayed: fractions,
            stopping: false,
        }
    }

    fn staged_subtitle_dialog(app: &ConverterApp, id: ItemId, path: &str) -> SubtitleDialog {
        let ex = app.extras.get(&id).cloned().unwrap_or_default();
        SubtitleDialog {
            item_id: id,
            path: path.to_string(),
            name: Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            available: ex.subtitles.clone(),
            embedded_rx: None,
            embedded: None,
            embedded_error: None,
            error: None,
            hint: None,
            subtitles: ex.subtitles.clone(),
            removed_subtitles: ex.removed_subtitles.clone(),
            burn_in: ex.burn_in,
            subtitle_style: ex.subtitle_style,
        }
    }

    #[test]
    fn subtitle_dialog_cancel_discards_all_staged_changes_and_apply_writes_once() {
        let mut app = test_app();
        let id = push_draft(&mut app, "H:/src/movie.mp4");
        let initial = TaskExtras {
            subtitles: vec!["H:/src/movie.srt".into()],
            removed_subtitles: vec![1],
            burn_in: false,
            subtitle_style: SubtitleStyle::Auto,
            ..Default::default()
        };
        app.extras.insert(id, initial.clone());
        let mut dlg = staged_subtitle_dialog(&app, id, "H:/src/movie.mp4");
        // User toggles everything, then cancels (drops the dialog).
        dlg.subtitles = vec!["H:/src/other.ass".into()];
        dlg.removed_subtitles.clear();
        dlg.burn_in = true;
        dlg.subtitle_style = SubtitleStyle::Unified;
        drop(dlg);
        assert_eq!(app.extras.get(&id), Some(&initial), "cancelling leaves extras untouched");

        // Applying writes all four staged fields in a single commit.
        let mut dlg = staged_subtitle_dialog(&app, id, "H:/src/movie.mp4");
        dlg.subtitles = vec!["H:/src/other.ass".into()];
        dlg.removed_subtitles = vec![2, 3];
        dlg.burn_in = true;
        dlg.subtitle_style = SubtitleStyle::Unified;
        let entry = app.extras.entry(dlg.item_id).or_default();
        entry.subtitles = dlg.subtitles.clone();
        entry.removed_subtitles = dlg.removed_subtitles.clone();
        entry.burn_in = dlg.burn_in;
        entry.subtitle_style = dlg.subtitle_style;
        let committed = app.extras.get(&id).unwrap();
        assert_eq!(committed.subtitles, vec!["H:/src/other.ass".to_string()]);
        assert_eq!(committed.removed_subtitles, vec![2, 3]);
        assert!(committed.burn_in);
        assert_eq!(committed.subtitle_style, SubtitleStyle::Unified);
    }

    #[test]
    fn unsupported_container_subtitle_can_be_deselected_and_cleared() {
        let mut app = test_app();
        app.template = template_by_id("prores-mov").unwrap();
        app.selected_backend = Some("prores_cpu");
        let id = push_draft(&mut app, "H:/src/movie.mp4");
        let bad = "H:/src/movie.ass".to_string();
        app.extras.insert(id, TaskExtras { subtitles: vec![bad.clone()], ..Default::default() });
        let mut dlg = staged_subtitle_dialog(&app, id, "H:/src/movie.mp4");
        let checked = dlg.subtitles.iter().any(|s| s.eq_ignore_ascii_case(&bad));
        let supported = crate::p0::subtitle_supported(&bad, app.template.container);
        assert!(!supported && checked);
        assert!(supported || checked, "incompatible checked row stays clickable");
        dlg.subtitles.retain(|s| !s.eq_ignore_ascii_case(&bad));
        assert!(dlg.subtitles.is_empty());
        app.extras.entry(id).or_default().subtitles = dlg.subtitles.clone();
        let inputs = app.current_inputs();
        assert!(crate::task_exec::validate_task_inputs(&app.now_params(), &inputs).is_ok());
    }

    #[test]
    fn enqueue_rejects_container_incompatible_subtitle_before_sealing() {
        let dir = std::env::temp_dir().join(format!("anque-preflight-subs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("movie.mp4");
        std::fs::write(&src, b"fixture").unwrap();
        let out = dir.join("never_created_out");
        let mut app = test_app();
        app.template = template_by_id("prores-mov").unwrap();
        app.selected_backend = Some("prores_cpu");
        app.output_text = out.to_string_lossy().into_owned();
        let id = push_draft(&mut app, &src.to_string_lossy());
        app.extras.insert(id, TaskExtras { subtitles: vec![dir.join("movie.ass").to_string_lossy().into_owned()], ..Default::default() });
        app.enqueue_draft_task();
        assert!(app.tasks.is_empty());
        assert_eq!(app.queue.len(), 1, "draft survives a rejected enqueue");
        assert!(app.notice.is_some());
        assert!(!out.exists(), "a doomed preflight does not create the output folder");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_update_on_completed_task_requires_explicit_rerun() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        push_draft(&mut app, "H:/src/a.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        app.tasks.mark_completed(id, 1, 0);
        let mut item = FileItem::from_path(1, "H:/src/a.mp4".into());
        item.status = RowStatus::Done { final_path: "H:/out/a.mp4".into() };
        app.task_results.insert(id, vec![item]);

        app.apply_action(Action::BeginEditTask(id), &ctx);
        assert!(!app.edit_is_dirty());
        app.update_task_snapshot();
        assert!(app.confirm_rerun_dialog, "clean update on a completed task asks first");
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Completed { done: 1, failed: 0 });
        assert_eq!(app.task_results.get(&id).map(|v| v.len()), Some(1), "results survive until confirmed");
        app.confirm_rerun_dialog = false;
        app.finish_cancel_task_edit();
        assert!(app.editing.is_none());
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Completed { done: 1, failed: 0 });

        app.apply_action(Action::BeginEditTask(id), &ctx);
        app.update_task_snapshot();
        assert!(app.confirm_rerun_dialog);
        app.commit_task_snapshot_update();
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Queued);
        assert!(app.task_results.get(&id).is_none());
        assert!(!app.confirm_rerun_dialog);
    }

    #[test]
    fn clean_update_on_interrupted_task_preserves_partial_progress() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        push_draft(&mut app, "H:/src/a.mp4");
        push_draft(&mut app, "H:/src/b.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        let input_ids: Vec<u64> = app.tasks.tasks()[0].inputs.iter().map(|i| i.id).collect();
        app.tasks.set_state(id, TaskState::Running);
        let mut b = FileItem::from_path(input_ids[1], "H:/src/b.mp4".into());
        b.status = RowStatus::Done { final_path: "H:/out/b.mp4".into() };
        let a_pending = FileItem::from_path(input_ids[0], "H:/src/a.mp4".into());
        app.active_items = vec![a_pending, b];
        app.archive_active_task(id, true);
        app.apply_action(Action::BeginEditTask(id), &ctx);
        assert!(!app.edit_is_dirty());
        app.update_task_snapshot();
        assert!(app.editing.is_none());
        assert!(!app.confirm_rerun_dialog);
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Interrupted { completed_inputs: vec![input_ids[1]] });
        assert_eq!(app.tasks.pending_inputs(id).iter().map(|i| i.id).collect::<Vec<_>>(), vec![input_ids[0]]);
        assert_eq!(app.task_results.get(&id).map(|v| v.len()), Some(1));
    }

    #[test]
    fn modal_shortcuts_are_blocked_by_every_dialog() {
        let mut app = test_app();
        assert!(!app.modal_blocks_list_shortcuts());
        app.settings_dialog = true;
        assert!(app.modal_blocks_list_shortcuts(), "settings dialog blocks F2/Space on cards behind it");
        app.settings_dialog = false;
        app.confirm_rerun_dialog = true;
        assert!(app.modal_blocks_list_shortcuts());
        app.confirm_rerun_dialog = false;
        app.clear_tasks_dialog = true;
        assert!(app.modal_blocks_list_shortcuts());
    }

    #[test]
    fn forced_suffix_reverts_to_original_when_conflict_clears() {
        let dir = std::env::temp_dir().join(format!("anque-name-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        std::fs::write(&src, b"fixture").unwrap();
        let other = dir.join("out");
        let mut app = test_app();
        app.file_name_mode = FileNameMode::Original;
        app.output_text = dir.to_string_lossy().into_owned();
        push_draft(&mut app, &src.to_string_lossy());
        assert_eq!(app.effective_file_name_mode(), FileNameMode::RandomSuffix);
        assert_eq!(app.file_name_mode, FileNameMode::Original, "the user's choice is never overwritten");
        assert_eq!(app.now_params().file_name_mode, FileNameMode::RandomSuffix);
        app.output_text = other.to_string_lossy().into_owned();
        assert_eq!(app.effective_file_name_mode(), FileNameMode::Original);
        assert_eq!(app.now_params().file_name_mode, FileNameMode::Original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transport_start_enabled_with_nonempty_draft_and_seal_returns_task_id() {
        let dir = std::env::temp_dir().join(format!("anque-seal-start-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        std::fs::write(&src, b"fixture").unwrap();
        let mut app = test_app();
        app.output_text = dir.join("out").to_string_lossy().into_owned();
        assert!(!app.transport_start_enabled());
        push_draft(&mut app, &src.to_string_lossy());
        assert!(app.transport_start_enabled(), "a non-empty draft enables the primary Start button");
        let id = app.seal_draft_task(true).unwrap();
        assert_eq!(app.tasks.len(), 1);
        assert!(app.tasks.get(id).unwrap().checked);
        assert!(app.queue.is_empty());
        assert_eq!(app.tasks.get(id).unwrap().params.backend_key, "h264_cpu");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn seal_uses_only_confirmed_available_backend() {
        let dir = std::env::temp_dir().join(format!("anque-confirmed-be-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        std::fs::write(&src, b"fixture").unwrap();
        let mut app = test_app();
        app.output_text = dir.join("out").to_string_lossy().into_owned();
        app.selected_backend = None;
        app.availability = ALL_BACKENDS.iter().map(|b| {
            let state = if b.key == "h264_intel" || b.key == "h264_cpu" { ProbeState::Available } else { ProbeState::Pending };
            (b.key, state)
        }).collect();
        push_draft(&mut app, &src.to_string_lossy());
        let id = app.seal_draft_task(true).unwrap();
        assert_eq!(app.tasks.get(id).unwrap().params.backend_key, "h264_intel", "untested h264_nvidia is never frozen");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_confirmed_backend_defers_seal_and_clears_on_template_switch() {
        let dir = std::env::temp_dir().join(format!("anque-deferred-seal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        std::fs::write(&src, b"fixture").unwrap();
        let mut app = test_app();
        app.output_text = dir.join("out").to_string_lossy().into_owned();
        app.selected_backend = None;
        app.availability = ALL_BACKENDS.iter().map(|b| (b.key, ProbeState::Pending)).collect();
        push_draft(&mut app, &src.to_string_lossy());
        assert!(app.seal_draft_task(true).is_none());
        assert!(app.tasks.is_empty());
        assert!(app.notice.is_some());
        assert_eq!(app.pending_seal_after_probe, Some((true, VideoCodec::H264)));
        app.apply_action(Action::SelectTemplate(template_by_id("h264-mkv").unwrap()), &egui::Context::default());
        assert_eq!(app.pending_seal_after_probe, None, "switching template abandons the deferred auto-start");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_input_views_merges_live_results_and_archive_in_input_order() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        push_draft(&mut app, "H:/src/a.mp4");
        push_draft(&mut app, "H:/src/b.mp4");
        push_draft(&mut app, "H:/src/c.mp4");
        app.enqueue_draft_task();
        let task = app.tasks.tasks()[0].clone();
        let ids: Vec<u64> = task.inputs.iter().map(|i| i.id).collect();
        let mut a = FileItem::from_path(ids[0], "H:/src/a.mp4".into());
        a.status = RowStatus::Done { final_path: "H:/out/a.mp4".into() };
        a.auto_color = Some(crate::hdr2sdr::HdrSource::Pq);
        let mut b = FileItem::from_path(ids[1], "H:/src/b.mp4".into());
        b.status = RowStatus::Running { pct: Some(0.4), eta: Some(2.0), finalizing: false };
        app.task_results.insert(task.id, vec![a]);
        app.batch = Some(fake_batch(&task, vec![1.0, 0.4, 0.0]));
        app.active_items = vec![
            FileItem::from_path(ids[0], "H:/src/a.mp4".into()),
            b,
            FileItem::from_path(ids[2], "H:/src/c.mp4".into()),
        ];
        let views = app.task_input_views(&task);
        assert_eq!(views.len(), 3);
        assert_eq!(views.iter().map(|v| v.id).collect::<Vec<_>>(), ids);
        assert_eq!(views[0].final_path.as_deref(), Some("H:/out/a.mp4"));
        assert_eq!(views[0].auto_color, Some(crate::hdr2sdr::HdrSource::Pq));
        assert!(matches!(views[1].status, RowStatus::Running { pct: Some(p), .. } if (p - 0.4).abs() < 1e-6));
        assert!(matches!(views[2].status, RowStatus::Pending));
        let chips = app.task_chips(&task);
        assert!(chips.iter().any(|c| c.contains("SDR") || c.contains("色彩")), "{chips:?}");
        let _ = ctx;
    }

    #[test]
    fn task_chips_includes_hdr_badge_from_results_and_live_items() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/hdr.mp4");
        app.enqueue_draft_task();
        let task = app.tasks.tasks()[0].clone();
        let id = task.inputs[0].id;
        let mut item = FileItem::from_path(id, "H:/src/hdr.mp4".into());
        item.auto_color = Some(crate::hdr2sdr::HdrSource::Hlg);
        app.task_results.insert(task.id, vec![item.clone()]);
        assert!(app.task_chips(&task).iter().any(|c| c.contains("1")));
        app.task_results.clear();
        app.batch = Some(fake_batch(&task, vec![0.0]));
        app.active_items = vec![item];
        assert!(app.task_chips(&task).iter().any(|c| c.contains("1")));
    }

    #[test]
    fn task_failed_files_returns_all_failures_sorted_by_input_order() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/a.mp4");
        push_draft(&mut app, "H:/src/b.mp4");
        push_draft(&mut app, "H:/src/c.mp4");
        app.enqueue_draft_task();
        let task = app.tasks.tasks()[0].clone();
        let ids: Vec<u64> = task.inputs.iter().map(|i| i.id).collect();
        let mut bad = |id: u64, name: &str| {
            let mut f = FileItem::from_path(id, name.into());
            f.status = RowStatus::Failed { detail: "encoder failed".into(), reason: Some(FailureReason::Unknown) };
            f
        };
        app.task_results.insert(task.id, vec![bad(ids[2], "H:/src/c.mp4"), bad(ids[0], "H:/src/a.mp4")]);
        let failed = app.task_failed_files(task.id, false);
        assert_eq!(failed.iter().map(|f| f.id).collect::<Vec<_>>(), vec![ids[0], ids[2]]);
        assert_eq!(app.task_failed_count(task.id, false), 2);
    }

    #[test]
    fn error_panel_reserved_height_covers_painted_galleys() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let painter = egui::Painter::new(ctx.clone(), egui::LayerId::background(), egui::Rect::from_min_size(Pos2::ZERO, vec2(600.0, 800.0)));
        let mut bad = |id: u64, name: &str, detail: &str| {
            let mut f = FileItem::from_path(id, name.into());
            f.status = RowStatus::Failed { detail: detail.into(), reason: Some(FailureReason::TargetSize) };
            f
        };
        let files = vec![bad(1, "a.mp4", "target-size check failed: assembled output is 12.30 MB, above the requested 10 MB cap"), bad(2, "非常长的中文文件名测试字幕片段第十集.mp4", "line1\nline2\nline3\nline4\nline5")];
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 1000.0));
        let layout = app.layout_error_panel(&painter, rect, &files[1], &files).unwrap();
        let reserved = app.task_error_panel_height(&painter, &files[1], &files, 420.0);
        assert!((reserved - layout.total_h).abs() < 0.01);
        assert!(reserved >= layout.raw_y + layout.raw_galley.size().y + 10.0 - rect.top());
        assert!(layout.file_list_h > 0.0);
    }

    #[test]
    fn rerun_failed_as_new_task_keeps_original_card_and_enqueues_only_failed() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        push_draft(&mut app, "H:/src/a.mp4");
        push_draft(&mut app, "H:/src/b.mp4");
        push_draft(&mut app, "H:/src/c.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        let ids: Vec<u64> = app.tasks.tasks()[0].inputs.iter().map(|i| i.id).collect();
        let mut done = FileItem::from_path(ids[0], "H:/src/a.mp4".into());
        done.status = RowStatus::Done { final_path: "H:/out/a.mp4".into() };
        let mut fail = |idx: usize| {
            let mut f = FileItem::from_path(ids[idx], format!("H:/src/{}.mp4", "abc".chars().nth(idx).unwrap()));
            f.status = RowStatus::Failed { detail: "no audio".into(), reason: Some(FailureReason::NoAudioTrack) };
            f
        };
        app.task_results.insert(id, vec![done, fail(1), fail(2)]);
        app.tasks.mark_completed(id, 1, 2);
        app.apply_action(Action::RerunFailedAsNewTask(id), &ctx);
        assert_eq!(app.tasks.len(), 2);
        assert_eq!(app.tasks.get(id).unwrap().state, TaskState::Completed { done: 1, failed: 2 });
        assert_eq!(app.task_results.get(&id).map(|v| v.len()), Some(3));
        let new_task = app.tasks.tasks()[1].clone();
        assert_eq!(new_task.inputs.iter().map(|i| i.id).collect::<Vec<_>>(), vec![ids[1], ids[2]]);
        assert!(new_task.checked);
        assert_eq!(new_task.state, TaskState::Queued);
    }

    #[test]
    fn rerun_failed_merge_clones_all_segments() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        push_draft(&mut app, "H:/src/a.mp4");
        push_draft(&mut app, "H:/src/b.mp4");
        app.select_task_kind(TaskKind::Merge);
        app.enqueue_draft_task();
        assert_eq!(app.tasks.len(), 1);
        let id = app.tasks.tasks()[0].id;
        let ids: Vec<u64> = app.tasks.tasks()[0].inputs.iter().map(|i| i.id).collect();
        // Merge has one synthetic slot-0 outcome keyed to the first input id.
        let mut bad = FileItem::from_path(ids[0], "H:/src/a.mp4".into());
        bad.status = RowStatus::Failed { detail: "merge failed".into(), reason: Some(FailureReason::EncoderFailed) };
        app.task_results.insert(id, vec![bad]);
        app.tasks.mark_completed(id, 0, 1);
        app.apply_action(Action::RerunFailedAsNewTask(id), &ctx);
        assert_eq!(app.tasks.len(), 2);
        let new_task = app.tasks.tasks()[1].clone();
        assert!(new_task.params.merge_sequence);
        assert_eq!(new_task.inputs.iter().map(|i| i.id).collect::<Vec<_>>(), ids);
    }

    #[test]
    fn clear_tasks_requires_confirmation_and_keeps_flag_clean() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        push_draft(&mut app, "H:/src/a.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        app.task_results.insert(id, vec![FileItem::from_path(1, "H:/out/a.mp4".into())]);
        app.apply_action(Action::ClearTasks, &ctx);
        assert!(app.clear_tasks_dialog);
        assert_eq!(app.tasks.len(), 1);
        assert_eq!(app.task_results.len(), 1);
        app.clear_all_tasks_now();
        assert!(app.tasks.is_empty());
        assert!(app.task_results.is_empty());
        assert!(!app.clear_tasks_dialog);
    }

    #[test]
    fn natural_sort_orders_episodes_numerically_and_case_insensitively() {
        let mut names = vec!["EP10.mkv", "ep2.mkv", "EP1.mkv", "b.mkv", "A.mkv"];
        names.sort_by(|a, b| natural_cmp(std::ffi::OsStr::new(a), std::ffi::OsStr::new(b)));
        assert_eq!(names, vec!["A.mkv", "b.mkv", "EP1.mkv", "ep2.mkv", "EP10.mkv"]);
        let mut seasons = vec!["Season 10", "Season 2", "Season 1"];
        seasons.sort_by(|a, b| natural_cmp(std::ffi::OsStr::new(a), std::ffi::OsStr::new(b)));
        assert_eq!(seasons, vec!["Season 1", "Season 2", "Season 10"]);
    }

    #[test]
    fn walk_videos_ignores_deep_or_cyclic_junctions() {
        let base = std::env::temp_dir().join(format!("anque-walk-videos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut deep = base.clone();
        for i in 0..40 {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("EP10.mkv"), b"x").unwrap();
        std::fs::write(base.join("EP2.mkv"), b"x").unwrap();
        std::fs::write(base.join("cover.jpg"), b"x").unwrap();
        let found = videos_in_folder(&base.to_string_lossy());
        assert_eq!(found.len(), 1, "depth cap prevents deep recursion");
        assert!(found[0].ends_with("EP2.mkv"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn load_list_file_strips_quotes_and_reports_missing_lines() {
        let dir = std::env::temp_dir().join(format!("anque-list-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vid = dir.join("clip.mp4");
        std::fs::write(&vid, b"fixture").unwrap();
        let list = dir.join("list.txt");
        let content = format!("# comment\n\n\"{}\"\nnope.mp4\n", vid.display());
        std::fs::write(&list, content).unwrap();
        let mut app = test_app();
        assert_eq!(app.load_list_file(&list.to_string_lossy()).unwrap(), 1);
        assert_eq!(app.queue.len(), 1);
        assert_eq!(app.queue[0].path, vid.to_string_lossy().into_owned());
        assert!(app.status_text.contains("1"));

        // UTF-16LE with BOM is decoded without a third-party crate.
        let mut utf16 = vec![0xFF, 0xFE];
        for unit in format!("\"{}\"\n", vid.display()).encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&list, utf16).unwrap();
        let mut app = test_app();
        assert_eq!(app.load_list_file(&list.to_string_lossy()).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_files_via_all_filter_counts_skipped_extensions() {
        let mut app = test_app();
        let rep = app.add_paths(vec!["x.mp4".into(), "note.srt".into(), "cover.jpg".into()]);
        assert_eq!(rep, AddReport { added: 1, duplicates: 0, skipped_unsupported: 2 });
        assert_eq!(app.queue.len(), 1);
        app.report_add_feedback(rep, "added".into());
        assert!(app.notice.is_some());
    }

    #[test]
    fn clear_draft_soft_subtitles_removes_only_unburned_tracks() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let a = push_draft(&mut app, "H:/src/a.mp4");
        let b = push_draft(&mut app, "H:/src/b.mp4");
        push_draft(&mut app, "H:/src/c.mp4");
        app.extras.insert(a, TaskExtras { subtitles: vec!["H:/src/a.srt".into()], ..Default::default() });
        app.extras.insert(b, TaskExtras { subtitles: vec!["H:/src/b.srt".into()], burn_in: true, ..Default::default() });
        app.select_task_kind(TaskKind::Merge);
        assert_eq!(app.merge_draft_problem(), Some("merge_soft_subs_short"));
        app.apply_action(Action::ClearDraftSoftSubtitles, &ctx);
        assert!(app.extras.get(&a).unwrap().subtitles.is_empty());
        assert_eq!(app.extras.get(&b).unwrap().subtitles, vec!["H:/src/b.srt".to_string()]);
        assert_eq!(app.merge_draft_problem(), None);
    }

    #[test]
    fn button_label_never_exceeds_button_rect() {
        assert_eq!(button_text_budget(120.0, false), 104.0);
        assert_eq!(button_text_budget(120.0, true), 82.0);
        assert_eq!(button_text_budget(20.0, true), 0.0);
        let ctx = egui::Context::default();
        let painter = egui::Painter::new(ctx, egui::LayerId::background(), Rect::from_min_size(Pos2::ZERO, vec2(300.0, 100.0)));
        let font = theme::font(theme::scale::BODY);
        let long = "这是一个非常非常长的按钮标签用来测试限宽省略是否生效不会被画出框外";
        let shown = painter.layout_no_wrap(long.to_string(), font, Color32::WHITE);
        assert!(shown.size().x > button_text_budget(120.0, false));
    }

    /// Collect painted text galleys (text + top-left and size of the galley
    /// box) from egui's nested shape list. Used by layout regressions without
    /// a GPU.
    fn collect_text_galleys(shape: &egui::Shape, out: &mut Vec<(String, Pos2, Vec2)>) {
        match shape {
            egui::Shape::Text(t) => {
                // A centered galley carries a negative rect.min relative to its
                // paint origin; translate the whole rect to get the real box.
                let painted = t.galley.rect.translate(t.pos.to_vec2());
                out.push((t.galley.text().to_string(), painted.min, painted.size()));
            }
            egui::Shape::Vec(items) => {
                for item in items {
                    collect_text_galleys(item, out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn startup_centers_the_decorated_outer_rect_not_only_the_client_area() {
        // Real geometry measured from Windows at 100% DPI: the restored
        // 1280x780 client area has a 1296x819 outer frame (8 px borders and
        // title bar chrome). Centering the outer frame on 2560x1440 lands at
        // (632, 310): the first-run eframe placement was (640, 330), visibly
        // right/below center because it treated the inner size as an outer top-left.
        let pos = centered_outer_position(vec2(2560.0, 1440.0), vec2(1296.0, 819.0)).unwrap();
        assert_eq!(pos, pos2(632.0, 310.0));
        let outer_center = pos + vec2(1296.0, 819.0) * 0.5;
        assert!((outer_center.x - 1280.0).abs() <= 0.5 && (outer_center.y - 720.0).abs() <= 0.5, "{outer_center:?}");
        // First-run default geometry at this screen size (2217x1247 inner).
        assert_eq!(centered_outer_position(vec2(2560.0, 1440.0), vec2(2233.0, 1286.0)), Some(pos2(163.0, 77.0)));
        // An outer frame larger than a tiny monitor starts at the origin instead
        // of moving its title bar off-screen.
        assert_eq!(centered_outer_position(vec2(800.0, 600.0), vec2(900.0, 700.0)), Some(pos2(0.0, 0.0)));
        for bad in [vec2(f32::NAN, 1440.0), vec2(2560.0, f32::INFINITY), vec2(0.0, 1440.0), vec2(2560.0, -1.0)] {
            assert_eq!(centered_outer_position(bad, vec2(1296.0, 819.0)), None);
            assert_eq!(centered_outer_position(vec2(2560.0, 1440.0), bad), None);
        }
    }

    #[test]
    fn magnified_presets_preserve_workspace_until_the_work_area_cap() {
        // Work area of the 2560×1440 test display with its 48-point taskbar.
        let work = Some([2560.0, 1392.0]);
        let standard = [1913.0, 988.0];
        // Large fits comfortably: its target is the same logical workspace at
        // 1.25× the physical pixels.
        let large = magnified_window_target(standard, work, 1.0, 1.25).unwrap();
        assert!((large[0] - 1913.0).abs() < 0.001 && (large[1] - 988.0).abs() < 0.001);
        // Extra Large wants 1.5× but is capped inside the work area minus
        // frame/padding margins, never requesting a window behind the taskbar.
        let xl = magnified_window_target(standard, work, 1.0, 1.5).unwrap();
        let usable = [2560.0 - settings::WINDOW_GROWTH_SAFE_MARGINS[0], 1392.0 - settings::WINDOW_GROWTH_SAFE_MARGINS[1]];
        assert_eq!(usable, [2528.0, 1328.0]);
        assert!((xl[0] - usable[0] / 1.5).abs() < 0.001 && (xl[1] - usable[1] / 1.5).abs() < 0.001);
        assert!(xl[0] * 1.5 <= 2528.0 && xl[1] * 1.5 <= 1328.0);
        // A small window has room to grow by the full ratio, so its entire
        // logical workspace survives both larger presets.
        for new_factor in [1.25, 1.5] {
            let target = magnified_window_target([1040.0, 660.0], work, 1.0, new_factor).unwrap();
            assert!((target[0] - 1040.0).abs() < 0.001 && (target[1] - 660.0).abs() < 0.001);
        }
        // Reducing magnification never requests a shrink; a maximized-sized
        // window already at the cap has nowhere useful to grow; malformed
        // metrics are ignored rather than producing a NaN window size.
        assert_eq!(magnified_window_target(standard, work, 1.25, 1.0), None);
        assert_eq!(magnified_window_target(standard, work, 1.25, 1.25), None);
        assert_eq!(magnified_window_target([2540.0, 1350.0], work, 1.0, 1.25), None);
        for bad in [None, Some([0.0, 1392.0]), Some([f32::NAN, 1392.0]), Some([2560.0, f32::INFINITY])] {
            assert_eq!(magnified_window_target(standard, bad, 1.0, 1.25), None);
        }
        assert_eq!(magnified_window_target([f32::NAN, 988.0], work, 1.0, 1.25), None);
    }

    #[test]
    fn enlarged_windows_recenter_inside_the_work_area_not_behind_the_taskbar() {
        // 2560×1392 work area. Viewport geometry is already in effective egui
        // points: a 2530×1360 native outer frame at Extra Large reports as
        // 1686.67×906.67 points, which is what the runtime passes here.
        let work = [0.0, 0.0, 2560.0, 1392.0];
        let outer = vec2(1686.6, 906.6);
        let pos = centered_in_work_area(work, 1.5, outer).unwrap();
        // Returned in effective egui points; multiplying by zoom gives native
        // logical placement. Left/top margins remain, right and bottom fit.
        assert_eq!(pos, pos2(10.0, 10.0));
        let native = pos * 1.5;
        assert!(native.x >= 0.0 && native.x + 2530.0 <= 2560.0, "horizontal fit: {native:?}");
        assert!(native.y >= 0.0 && native.y + 1360.0 <= 1392.0, "vertical fit above taskbar: {native:?}");
        // Large: a 2393×1267 native outer frame reports as 1914.4×1013.6
        // points at 125% and sits centred with room on all sides.
        let large = centered_in_work_area(work, 1.25, vec2(1914.4, 1013.6)).unwrap();
        let native = large * 1.25;
        assert_eq!(large, pos2(66.0, 50.0));
        assert!(native.x >= 0.0 && native.x + 2393.0 <= 2560.0 && native.y >= 0.0 && native.y + 1267.0 <= 1392.0, "{native:?}");
        // A top/left dock simply shifts the area origin; it stays honoured.
        let shifted = centered_in_work_area([0.0, 48.0, 2560.0, 1344.0], 1.5, vec2(1680.0, 852.0)).unwrap();
        assert_eq!(shifted, pos2(13.0, 54.0));
        // Frames larger than the area pin to its origin rather than going negative.
        assert_eq!(centered_in_work_area(work, 1.5, vec2(2000.0, 1000.0)), Some(pos2(0.0, 0.0)));
        for bad_work in [[f32::NAN, 0.0, 2560.0, 1392.0], [0.0, 0.0, 0.0, 1392.0], [0.0, 0.0, 2560.0, -1.0]] {
            assert_eq!(centered_in_work_area(bad_work, 1.5, outer), None);
        }
        assert_eq!(centered_in_work_area(work, 0.0, outer), None);
        assert_eq!(centered_in_work_area(work, f32::INFINITY, outer), None);
        assert_eq!(centered_in_work_area(work, 1.5, vec2(f32::NAN, 1360.0)), None);
    }

    #[test]
    fn target_size_digits_share_the_label_and_unit_vertical_axis() {
        let mut app = test_app();
        app.lang = Lang::Zh;
        app.target_size_mb = Some(7);
        app.target_size_text = "7".into();
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx, Lang::Zh);
        theme::install_style(&ctx, ThemeKind::Light);
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1500.0, 960.0)));
        let ui_ctx = ctx.clone();
        let mut output = ctx.run_ui(input, |ui| app.update_ui(ui, &ui_ctx, None));
        // Headless test: no painter backend consumes the font-atlas upload.
        output.textures_delta.clear();
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect_text_galleys(&clipped.shape, &mut texts);
        }
        let find = |wanted: &str| {
            texts
                .iter()
                .filter(|(text, pos, _)| text == wanted && pos.x > 900.0)
                .cloned()
                .next()
                .unwrap_or_else(|| panic!("missing painted text {wanted:?} in sidebar; shapes: {texts:?}"))
        };
        let (_, number, number_size) = find("7");
        let (_, label, label_size) = find("目标大小≤");
        let (_, unit, unit_size) = find("MB");
        // egui 0.38's TextEdit defaults to LEFT_TOP. The target value must be
        // centered both horizontally between the label and unit and vertically
        // on the same axis as them. The editor is positioned from *layout*
        // advances; a painted galley rect also contains the typeface's side
        // bearings, which differ between proportional UI text and the caption
        // unit. Measure the same advances the layout code uses instead of
        // inferring the edit bounds from painted ink boxes.
        let (label_advance, unit_advance) = ctx.fonts_mut(|fonts| {
            let label = fonts.layout_no_wrap("目标大小≤".to_string(), theme::font(theme::scale::BODY), Color32::WHITE);
            let unit = fonts.layout_no_wrap("MB".to_string(), theme::font(theme::scale::CAPTION), Color32::WHITE);
            (label.size().x, unit.size().x)
        });
        let number_center_x = number.x + number_size.x * 0.5;
        let field_left = label.x - 12.0;
        let field_right = unit.x + unit_size.x + 12.0;
        let edit_left = field_left + 12.0 + label_advance + 10.0;
        let edit_right = field_right - 12.0 - unit_advance - 8.0;
        let expected_center_x = (edit_left + edit_right) * 0.5;
        assert!(
            (number_center_x - expected_center_x).abs() <= 1.0,
            "target value center x {number_center_x:.2} must be centered between prefix and unit at {expected_center_x:.2}: number {number:?}/{number_size:?}, label {label:?}/{label_size:?}, unit {unit:?}/{unit_size:?}"
        );
        assert!(number.x > label.x + label_size.x && number.x + number_size.x < unit.x, "value remains between prefix and suffix");
        assert!((number.y - label.y).abs() <= 1.5, "target digit {number:?} drifted from label {label:?}");
        assert!((number.y - unit.y).abs() <= 1.5, "target digit {number:?} drifted from unit {unit:?}");
    }

    /// The quiet Step 2 sentence shares one row with three action buttons
    /// (empty draft) or three buttons plus "Clear draft list" (populated).
    /// Japanese is the tight case: both the sentence and the buttons get wider
    /// there. The sentence must elide with a visible ellipsis and real gap
    /// before the first button in every language and both queue states.
    #[test]
    fn draft_header_sentence_elides_before_the_action_row_in_every_locale() {
        for lang in [Lang::En, Lang::Zh, Lang::Ja] {
            for populated in [true, false] {
                let mut app = test_app();
                app.lang = lang;
                if populated {
                    push_draft(&mut app, "H:/src/クリップ.mp4");
                }
                let ctx = egui::Context::default();
                theme::install_fonts(&ctx, lang);
                theme::install_style(&ctx, ThemeKind::Light);
                let mut input = egui::RawInput::default();
                // Captured desktop screenshot size (1222×952 client + frame).
                input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1222.0, 952.0)));
                let ui_ctx = ctx.clone();
                let mut output = ctx.run_ui(input, |ui| app.update_ui(ui, &ui_ctx, None));
                output.textures_delta.clear();
                let mut texts = Vec::new();
                for clipped in &output.shapes {
                    collect_text_galleys(&clipped.shape, &mut texts);
                }
                let raw_title = tr(lang, "step_2_add_files");
                // Six characters include the step number ("ステップ2" / "Step 2"),
                // so Step 1 above it on screen never matches this header.
                let prefix: String = raw_title.chars().take(6).collect();
                let (title, title_pos, title_size) = texts
                    .iter()
                    .filter(|(text, pos, _)| pos.x < 500.0 && text.starts_with(&prefix))
                    .min_by(|a, b| a.1.y.partial_cmp(&b.1.y).unwrap())
                    .cloned()
                    .unwrap_or_else(|| panic!("{lang:?} populated={populated}: missing Step 2 sentence"));
                let add_label = tr(lang, "add_files");
                let (_, add_text_pos, _) = texts
                    .iter()
                    .filter(|(text, pos, _)| text == add_label && pos.x < 900.0)
                    .min_by(|a, b| {
                        (a.1.y - title_pos.y).abs().partial_cmp(&(b.1.y - title_pos.y).abs()).unwrap()
                    })
                    .cloned()
                    .unwrap_or_else(|| panic!("{lang:?} populated={populated}: missing Add Files button label"));
                // Custom buttons centre a 13 px pad + 15 px icon + 7 px gap
                // before the label, so the Add Files plate begins at
                // `add_text_pos.x - 35`. Keep a visible 4 px gap at least.
                let title_right = title_pos.x + title_size.x;
                let first_button_left = add_text_pos.x - 35.0;
                assert!(
                    title_right <= first_button_left - 4.0,
                    "{lang:?} populated={populated}: title {title:?} ends at {title_right:.1}, first button begins at {first_button_left:.1}"
                );
                if lang == Lang::Ja && populated {
                    assert!(title.ends_with('…'), "Japanese populated header should demonstrate the elided path: {title:?}");
                }
            }
        }
    }

    #[test]
    fn target_size_input_rejects_zero_words_and_absurd_values_without_falling_back_silently() {
        let mut app = test_app();
        push_draft(&mut app, "H:/src/target-input.mp4");

        // A valid whole number activates target-size mode for that value.
        app.on_target_size_text_changed("7".into());
        assert_eq!((app.target_size_mb, app.target_size_text.as_str()), (Some(7), "7"));
        assert_eq!(app.now_params().targets_size(), Some(7));
        assert!(app.target_size_input_error().is_none());

        // Editing the active value to zero must not keep encoding at 7 in the
        // background: target mode turns off, the raw zero stays visible as an
        // inline error and no task can be queued while it is invalid.
        app.on_target_size_text_changed("0".into());
        assert_eq!(app.target_size_mb, None, "zero is never applied and the old 7 is not silently retained");
        assert_eq!(app.target_size_text, "0");
        assert_eq!(app.target_size_input_error(), Some(TargetSizeInputError::TooSmall));
        assert!(app.target_size_error_text(TargetSizeInputError::TooSmall).contains("1 MB"));
        assert_eq!(app.now_params().targets_size(), None);
        let tasks_before = app.tasks.len();
        app.enqueue_draft_task();
        assert_eq!(app.tasks.len(), tasks_before, "invalid zero blocks adding the task");
        let notice = app.notice.as_ref().expect("invalid target explains why enqueue was refused");
        assert!(matches!(notice.kind, NoticeKind::Warn));
        assert!(notice.title.contains("Invalid target size"), "{}", notice.title);
        assert!(notice.body.contains("at least 1 MB"), "{}", notice.body);
        assert_eq!(app.queue.len(), 1, "the draft and error stay in place for correction");

        // 100,000,000 MB ("1亿" written as digits) is well above the supported
        // range and is rejected, never passed through as a u32 to FFmpeg.
        for (raw, expected_error, expected_hint) in [
            ("100000000", TargetSizeInputError::TooLarge, "maximum 1,000,000 MB"),
            ("999999999999999999999999999999999999999", TargetSizeInputError::TooLarge, "maximum 1,000,000 MB"),
            ("1亿", TargetSizeInputError::NotWholeNumber, "Whole number only"),
            ("-5", TargetSizeInputError::NotWholeNumber, "Whole number only"),
            ("7.5", TargetSizeInputError::NotWholeNumber, "Whole number only"),
        ] {
            app.on_target_size_text_changed(raw.into());
            assert_eq!(app.target_size_mb, None, "{raw:?}");
            assert_eq!(app.target_size_input_error(), Some(expected_error), "{raw:?}");
            assert!(app.target_size_error_text(expected_error).contains(expected_hint), "{raw:?}");
            app.enqueue_draft_task();
            assert_eq!(app.tasks.len(), tasks_before, "{raw:?} must block enqueue");
            assert_eq!(app.target_size_text, raw, "the bad entry remains editable, not coerced");
        }

        // Correcting it to another in-range integer applies exactly that value
        // and allows the task to be sealed with the corrected snapshot.
        app.on_target_size_text_changed("128".into());
        assert_eq!(app.target_size_mb, Some(128));
        assert!(app.target_size_input_error().is_none());
        app.enqueue_draft_task();
        assert_eq!(app.tasks.len(), tasks_before + 1);
        assert_eq!(app.tasks.tasks().last().unwrap().params.target_size_mib, Some(128));

        // Clearing the field is the explicit way to leave target mode; blank
        // space is normalized to empty and normal quality-tier encoding resumes.
        app.on_target_size_text_changed("25".into());
        assert_eq!(app.target_size_mb, Some(25));
        app.on_target_size_text_changed("   ".into());
        assert_eq!(app.target_size_mb, None);
        assert!(app.target_size_text.is_empty());
        assert!(app.target_size_input_error().is_none());
        assert_eq!(app.now_params().targets_size(), None);
        assert!(app.now_params().supports_target_size(), "normal tier remains available when the cap is cleared");
        // Boundary values accepted by the same planner are usable.
        app.on_target_size_text_changed("1000000".into());
        assert_eq!(app.target_size_mb, Some(target_size::MAX_TARGET_MIB));
        assert!(app.target_size_input_error().is_none());
        app.on_target_size_text_changed("1000001".into());
        assert_eq!(app.target_size_input_error(), Some(TargetSizeInputError::TooLarge));
    }
}

include!("app_queue.rs");

include!("app_sidebar.rs");

include!("app_update.rs");

include!("app_p0.rs");
include!("app_merge.rs");
include!("app_settings.rs");

impl eframe::App for ConverterApp {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let gl = frame.gl().map(|ctx| ctx.as_ref());
        self.update_ui(ui, &ctx, gl);
    }
}

#[cfg(test)]
mod preference_persistence_tests {
    use super::task_ui_state_tests::{push_draft, test_app};
    use super::*;
    use serde_json::Value;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("anque-prefs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn headless_app_instances_never_write_the_operators_real_settings_file() {
        let app = test_app();
        assert!(app.settings_file.is_none(), "from_saved must not wire the real per-user profile; only new() does");
        let mut app = app;
        assert!(app.persist_preference(settings::Preference::Theme("light".into())));
    }

    #[test]
    fn snapshot_editing_persists_independent_preferences_without_leaking_working_copy_fields() {
        let dir = temp_dir("edit-isolation");
        let draft_out = dir.join("draft-output");
        let task_out = dir.join("task-output");
        std::fs::create_dir_all(&draft_out).unwrap();
        std::fs::create_dir_all(&task_out).unwrap();
        let draft_out = draft_out.to_string_lossy().into_owned();
        let task_out = task_out.to_string_lossy().into_owned();
        let config = dir.join("settings.json");
        let ctx = egui::Context::default();

        let mut app = test_app();
        assert!(!app.verify_output_integrity, "expensive post-encode integrity checks start off");
        app.settings_file = Some(config.clone());
        // Draft mode: real preferences are persisted through their own actions.
        app.output_text = draft_out.clone();
        app.flush_output_dir_preference();
        app.apply_action(Action::SetLang(Lang::Zh), &ctx);
        app.apply_action(Action::ToggleTheme, &ctx);
        app.apply_action(Action::SetNotifyOnSuccess(false), &ctx);
        app.apply_action(Action::SetNotifyVolume(35), &ctx);
        app.apply_action(Action::SetUiScale(UiScale::Large), &ctx);
        app.apply_action(Action::SetVerifyOutputIntegrity(true), &ctx);
        app.apply_action(Action::StepConcurrency(1), &ctx);
        let saved = settings::load_settings(&config);
        assert_eq!(saved.get("output_dir").and_then(Value::as_str), Some(draft_out.as_str()));
        assert_eq!(saved.get("language").and_then(Value::as_str), Some("zh"));
        assert_eq!(saved.get("theme").and_then(Value::as_str), Some("light"));
        assert_eq!(saved.get("notify_on_success").and_then(Value::as_bool), Some(false));
        assert_eq!(saved.get("notify_volume").and_then(Value::as_u64), Some(35));
        assert_eq!(saved.get("ui_scale").and_then(Value::as_str), Some("large"));
        assert_eq!(saved.get("verify_output_integrity").and_then(Value::as_bool), Some(true));
        assert_eq!(saved.get("concurrency").and_then(Value::as_i64), Some(2));
        assert!(app.verify_output_integrity);

        // Seal a task whose frozen recipe and destination differ from the draft.
        app.output_text = task_out.clone();
        app.quality = Quality::High;
        app.resolution = Resolution::Fhd1080;
        app.file_name_mode = FileNameMode::Custom;
        app.custom_name = "sealed task only".into();
        app.custom_name_dirty = true;
        push_draft(&mut app, "H:/src/a.mp4");
        app.enqueue_draft_task();
        let id = app.tasks.tasks()[0].id;
        assert_eq!(app.tasks.get(id).unwrap().params.output_dir, task_out);
        let saved = settings::load_settings(&config);
        assert_eq!(saved.get("output_dir").and_then(Value::as_str), Some(draft_out.as_str()), "enqueueing a task must not replace the saved draft destination");

        // The draft's own destination is what the user had before sealing the task.
        app.output_text = draft_out.clone();
        app.flush_output_dir_preference();

        // Entering the snapshot loads that task's working copy into the sidebar.
        app.enter_task_edit(id);
        assert_eq!(app.output_text, task_out);
        assert!(app.editing.is_some());

        // Independent preferences keep working while the working copy is loaded.
        app.apply_action(Action::ToggleTheme, &ctx); // light -> dark
        app.apply_action(Action::SetLang(Lang::Ja), &ctx);
        app.apply_action(Action::SetNotifyOnSuccess(true), &ctx);
        app.apply_action(Action::SetNotifyVolume(75), &ctx);
        app.apply_action(Action::SetUiScale(UiScale::ExtraLarge), &ctx);
        app.apply_action(Action::SetVerifyOutputIntegrity(false), &ctx);
        app.apply_action(Action::StepConcurrency(1), &ctx); // 2 -> 3
        app.window_size = Some([1400.0, 900.0]);
        app.window_resize_due = Some(Instant::now() - Duration::from_millis(1));
        app.poll_window_size(&ctx);
        // Typing in the sidebar while editing is a working-copy edit only.
        app.output_text = dir.join("typed-in-working-copy").to_string_lossy().into_owned();
        app.output_dirty_at = Some(Instant::now() - Duration::from_millis(1000));
        app.flush_output_dir_preference();

        let restored = settings::SavedState::from_map(&settings::load_settings(&config));
        assert_eq!(restored.output_dir, draft_out, "snapshot editing must never overwrite the saved draft destination");
        assert_eq!(restored.theme.as_deref(), Some("dark"), "theme changes during editing are still saved");
        assert_eq!(restored.language.as_deref(), Some("ja"), "language changes during editing are still saved");
        assert!(restored.notify_on_success, "notification switch changes during editing are still saved");
        assert_eq!(restored.notify_volume, 75, "volume changes during editing are still saved");
        assert_eq!(restored.ui_scale, UiScale::ExtraLarge, "interface scale changes during editing are still saved");
        assert!(!restored.verify_output_integrity, "integrity switch changes during editing are still saved");
        assert_eq!(restored.concurrency, 3, "concurrency is an app preference and stays saved while editing");
        assert_eq!(restored.window_size, Some([1400.0, 900.0]), "a resize during editing is still remembered");
        assert_eq!(app.saved_window_size, Some([1400.0, 900.0]));

        // No recipe or working-copy field is ever persisted.
        let raw = settings::load_settings(&config);
        for forbidden in [
            "quality", "template", "output_template", "resolution", "file_name_mode", "custom_name", "prores_profile",
            "output_content", "audio_format", "remux_only", "loudness", "copy_video_stream", "selected_backend",
        ] {
            assert!(!raw.contains_key(forbidden), "settings file must not contain draft/working-copy key {forbidden}");
        }

        // Leaving the editor restores the true draft, and the file stays intact.
        app.finish_cancel_task_edit();
        assert!(app.editing.is_none());
        assert_eq!(app.output_text, draft_out);
        assert_eq!(settings::SavedState::from_map(&settings::load_settings(&config)).output_dir, draft_out);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_preference_updates_leave_the_saved_file_unchanged() {
        let dir = temp_dir("invalid");
        let config = dir.join("settings.json");
        let mut map = serde_json::Map::new();
        map.insert("notify_volume".into(), Value::from(50));
        assert!(settings::save_settings(&map, &config));
        let before = std::fs::read(&config).unwrap();
        let mut app = test_app();
        app.settings_file = Some(config.clone());
        assert!(!app.persist_preference(settings::Preference::NotifyVolume(60)));
        assert_eq!(std::fs::read(&config).unwrap(), before, "an unoffered volume must not rewrite or normalize the file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
