#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod languages;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, PhysicalSize, Size, WebviewWindow, WindowEvent};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
#[cfg(windows)]
use winreg::{enums::*, RegKey};

const MIN_WINDOW_WIDTH: u32 = 520;
const MIN_WINDOW_HEIGHT: u32 = 390;
const FALLBACK_WINDOW_WIDTH: u32 = 720;
const FALLBACK_WINDOW_HEIGHT: u32 = 520;
const PORTRAIT_WINDOW_WIDTH_RATIO: f32 = 0.9;
const WINDOW_SIZE_SAVE_DEBOUNCE_MS: u64 = 300;
const GITHUB_OWNER: &str = "neko-legends";
const CONTROL_CENTER_REPO: &str = "neko-legends-control-center";
const TOOLS_CATALOG_URL: &str = "https://nekolegends.com/res/nekoLegendsControlCenter/tools.json";
const UNDER_DEVELOPMENT_CATEGORY: &str = "Under Development";
const RELEASED_TOOLS_CATEGORY: &str = "Released Tools";
const LEGACY_RELEASED_WORK_STUFF_CATEGORY: &str = "Released Work Stuff";
const FUN_STUFF_CATEGORY: &str = "Fun Stuff";
#[cfg_attr(not(windows), allow(dead_code))]
const VENICE_MEDIA_LOCAL_ID: &str = "venice-media-local";
#[cfg_attr(not(windows), allow(dead_code))]
const VENICE_MEDIA_LOCAL_DISPLAY_NAME: &str = "Venice Media Local";
const AGENT_API_REGISTRY_FILE: &str = "agent-api-registry.json";
const CAPABILITY_PROVIDER_CATALOG_FILE: &str = "capability-provider-catalog.v1.json";
const CAPABILITY_PROVIDER_SCHEMA_VERSION: &str = "1.0";
const MAX_INSTALLED_APP_VERSIONS: usize = 2;
const RELEASE_SCAN_BATCH_SIZE: usize = 2;
const RELEASE_SCAN_BATCH_DELAY_MS: u64 = 750;
const RELEASE_SCAN_BATCH_SPREAD_MS: u64 = 100;

static RUNNING_APPS: OnceLock<Mutex<BTreeMap<String, RunningApp>>> = OnceLock::new();
static RUNNING_APP_REAPER: OnceLock<()> = OnceLock::new();

/// A second Launch of the same app this soon after the first is treated as a
/// double-click and ignored instead of restarting the app.
const RELAUNCH_DEBOUNCE: Duration = Duration::from_secs(2);
/// How long a relaunch waits for the running copy to quit on its own before
/// force-killing it.
const RELAUNCH_GRACEFUL_TIMEOUT: Duration = Duration::from_secs(5);
const RUNNING_APP_REAP_INTERVAL: Duration = Duration::from_secs(5);

struct RunningApp {
    child: Child,
    launched_at: Instant,
}
static WINDOW_SIZE_SAVE_STATE: OnceLock<Mutex<WindowSizeSaveState>> = OnceLock::new();
static CAPABILITY_CATALOG_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Default)]
struct WindowSizeSaveState {
    pending: Option<PhysicalSize<u32>>,
    worker_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LauncherApp {
    id: String,
    name: String,
    repo: String,
    description: String,
    accent: String,
    icon: String,
    #[serde(default = "default_category")]
    category: String,
    #[serde(default)]
    previous_categories: Vec<String>,
    executable_path: Option<String>,
    installed_version: Option<String>,
    selected_version: Option<String>,
    #[serde(default)]
    installed_versions: Vec<InstalledVersion>,
    latest_version: Option<String>,
    release_url: Option<String>,
    release_checked_at: Option<String>,
    release_notes: Option<String>,
    #[serde(default)]
    release_options: Vec<ReleaseOption>,
    #[serde(default)]
    package_preference: PackagePreference,
    package_path: Option<String>,
    demo_url: Option<String>,
    #[serde(default)]
    status: ToolStatus,
    #[serde(default = "default_true")]
    visible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstalledVersion {
    version: String,
    executable_path: Option<String>,
    package_path: Option<String>,
    installed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum ToolStatus {
    Available,
    ComingSoon,
}

impl Default for ToolStatus {
    fn default() -> Self {
        Self::Available
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum PackagePreference {
    Portable,
    Installer,
}

impl Default for PackagePreference {
    fn default() -> Self {
        Self::Portable
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseOption {
    tag_name: String,
    html_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppSettings {
    theme: String,
    compact_labels: bool,
    #[serde(default = "default_true")]
    use_remote_catalog: bool,
    #[serde(default)]
    agent_control_auto_start: bool,
    #[serde(default = "default_categories")]
    categories: Vec<String>,
    window_width: Option<u32>,
    window_height: Option<u32>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "neko-tron".to_string(),
            compact_labels: false,
            use_remote_catalog: true,
            agent_control_auto_start: false,
            categories: default_categories(),
            window_width: None,
            window_height: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlCenterState {
    settings: AppSettings,
    apps: Vec<LauncherApp>,
    build_version: String,
    data_dir: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveSettingsRequest {
    theme: Option<String>,
    compact_labels: Option<bool>,
    use_remote_catalog: Option<bool>,
    agent_control_auto_start: Option<bool>,
    categories: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveExecutableRequest {
    app_id: String,
    executable_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveLayoutRequest {
    apps: Vec<LauncherApp>,
    categories: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchRequest {
    app_id: String,
    version: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LaunchResult {
    apps: Vec<LauncherApp>,
    relaunched: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseScanProgress {
    current: usize,
    total: usize,
    app_id: String,
    app_name: String,
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadRequest {
    app_id: String,
    version: Option<String>,
    package_preference: Option<PackagePreference>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum AgentControlAction {
    Status,
    Scan,
    Download,
    Update,
    Launch,
    OpenFolder,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentControlCommand {
    id: Option<String>,
    action: AgentControlAction,
    app_id: Option<String>,
    version: Option<String>,
    package_preference: Option<PackagePreference>,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    body: Option<String>,
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
    /// The asset's address in the GitHub API. Private repos only hand out files there.
    #[serde(default)]
    url: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadResult {
    apps: Vec<LauncherApp>,
    file_path: String,
    install_folder: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentControlInfo {
    root_dir: String,
    inbox_dir: String,
    outbox_dir: String,
    history_dir: String,
    state_path: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentControlResponse {
    id: Option<String>,
    action: Option<AgentControlAction>,
    app_id: Option<String>,
    ok: bool,
    message: String,
    processed_at: String,
    data: serde_json::Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentControlPollResult {
    processed_count: usize,
    apps: Vec<LauncherApp>,
    info: AgentControlInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentApiRegistryEntry {
    app_id: String,
    app_name: String,
    default_port: u16,
    bind_address: String,
    port: u16,
    enabled: bool,
    url: String,
    openapi_url: String,
    busy: bool,
    active_job_id: Option<String>,
    last_seen: Option<String>,
    note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentApiRegistry {
    updated_at: String,
    apps: Vec<AgentApiRegistryEntry>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentApiPortConflict {
    port: u16,
    app_ids: Vec<String>,
    app_names: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentApiDashboard {
    registry_path: String,
    updated_at: String,
    apps: Vec<AgentApiRegistryEntry>,
    conflicts: Vec<AgentApiPortConflict>,
    next_available_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityProviderCatalog {
    schema_version: String,
    catalog_kind: String,
    generated_at: String,
    provider: CapabilityCatalogProvider,
    sources: CapabilityCatalogSources,
    apps: Vec<CapabilityCatalogApp>,
    file_commands: Vec<CapabilityFileCommand>,
    capabilities: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityCatalogProvider {
    id: String,
    display_name: String,
    version: String,
    kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityCatalogSources {
    effective_catalog: CapabilityCatalogVersionedSource,
    agent_api_registry: CapabilityCatalogVersionedSource,
    agent_control: CapabilityCatalogAgentControlSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityCatalogVersionedSource {
    source_id: String,
    relative_name: String,
    version: Option<String>,
    updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityCatalogAgentControlSource {
    source_id: String,
    relative_name: String,
    configured: bool,
    reachable: bool,
    available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityCatalogApp {
    app_id: String,
    app_name: String,
    cataloged: bool,
    catalog_status: Option<ToolStatus>,
    installed: bool,
    installed_version: Option<String>,
    selected_version: Option<String>,
    installed_versions: Vec<String>,
    latest_version: Option<String>,
    update_available: bool,
    agent_api_registered: bool,
    api_configured: bool,
    api_reachable: bool,
    provider_ready: bool,
    agent_api: Option<CapabilityCatalogAgentApi>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityCatalogAgentApi {
    bind_address: Option<String>,
    port: u16,
    url: Option<String>,
    openapi_url: Option<String>,
    busy: bool,
    active_job_id: Option<String>,
    last_seen: Option<String>,
    reachability_checked_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityFileCommand {
    action: String,
    capability_id: String,
    requires_app_id: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveAgentApiPortRequest {
    app_id: String,
    port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlCenterUpdate {
    current_version: String,
    latest_version: Option<String>,
    release_url: Option<String>,
    release_notes: Option<String>,
    checked_at: String,
    update_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolsCatalog {
    #[serde(default = "default_catalog_version")]
    catalog_version: u32,
    updated_at: Option<String>,
    tools: Vec<LauncherApp>,
}

fn default_true() -> bool {
    true
}

fn default_catalog_version() -> u32 {
    21
}

fn default_category() -> String {
    RELEASED_TOOLS_CATEGORY.to_string()
}

fn is_under_development_category(category: &str) -> bool {
    category
        .trim()
        .eq_ignore_ascii_case(UNDER_DEVELOPMENT_CATEGORY)
}

fn has_public_release(launcher_app: &LauncherApp) -> bool {
    launcher_app.latest_version.is_some() || !launcher_app.release_options.is_empty()
}

fn is_coming_soon_app(launcher_app: &LauncherApp) -> bool {
    !has_public_release(launcher_app)
        && (launcher_app.status == ToolStatus::ComingSoon
            || is_under_development_category(&launcher_app.category))
}

fn normalize_development_status(launcher_app: &mut LauncherApp) {
    if is_coming_soon_app(launcher_app) {
        launcher_app.status = ToolStatus::ComingSoon;
        launcher_app.category = UNDER_DEVELOPMENT_CATEGORY.to_string();
    }
}

/// An app with a public release is available: it leaves "Under Development"
/// for "Released Tools". Any other category (catalog or user-made) is kept.
fn promote_released_app(launcher_app: &mut LauncherApp) {
    launcher_app.status = ToolStatus::Available;
    if is_under_development_category(&launcher_app.category) {
        launcher_app.category = RELEASED_TOOLS_CATEGORY.to_string();
    }
}

fn clear_coming_soon_release_state(launcher_app: &mut LauncherApp) {
    launcher_app.latest_version = None;
    launcher_app.release_url = None;
    launcher_app.release_checked_at = None;
    launcher_app.release_notes = Some("Coming soon.".to_string());
    launcher_app.release_options = Vec::new();
}

fn apply_no_public_release(launcher_app: &mut LauncherApp, checked_at: &str) {
    launcher_app.latest_version = None;
    launcher_app.release_url = Some(format!(
        "https://github.com/{}/{}/releases",
        GITHUB_OWNER, launcher_app.repo
    ));
    launcher_app.release_checked_at = Some(checked_at.to_string());
    launcher_app.release_options = Vec::new();
    if is_coming_soon_app(launcher_app) {
        normalize_development_status(launcher_app);
        launcher_app.release_notes = Some("Coming soon.".to_string());
    } else {
        launcher_app.release_notes = Some("No public releases found yet.".to_string());
    }
}

// "Under Development" is no longer a section: unreleased apps stay in the
// catalog, so a scan can promote them, but the launcher does not show them.
fn default_categories() -> Vec<String> {
    vec![
        RELEASED_TOOLS_CATEGORY.to_string(),
        FUN_STUFF_CATEGORY.to_string(),
    ]
}

fn clean_category_label(category: &str) -> String {
    let mut value = category.trim().to_string();
    loop {
        let trimmed = value.trim();
        let without_prefix = trimmed.strip_prefix("-=").map(str::trim).unwrap_or(trimmed);
        let next_value = without_prefix
            .strip_suffix("=-")
            .map(str::trim)
            .unwrap_or(without_prefix)
            .to_string();
        if next_value == value {
            break;
        }
        value = next_value;
    }
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.eq_ignore_ascii_case(RELEASED_TOOLS_CATEGORY)
        || value.eq_ignore_ascii_case(LEGACY_RELEASED_WORK_STUFF_CATEGORY)
    {
        RELEASED_TOOLS_CATEGORY.to_string()
    } else if value.eq_ignore_ascii_case(FUN_STUFF_CATEGORY) {
        FUN_STUFF_CATEGORY.to_string()
    } else if value.eq_ignore_ascii_case(UNDER_DEVELOPMENT_CATEGORY) {
        UNDER_DEVELOPMENT_CATEGORY.to_string()
    } else if value.is_empty() {
        default_category()
    } else {
        value
    }
}

fn normalize_categories(categories: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::new();
    for category in categories {
        let label = clean_category_label(&category);
        if is_under_development_category(&label) {
            continue;
        }
        if !normalized.iter().any(|existing| existing == &label) {
            normalized.push(label);
        }
    }
    if normalized.is_empty() {
        default_categories()
    } else {
        let mut ordered = Vec::new();
        for category in default_categories() {
            if normalized.iter().any(|candidate| candidate == &category) {
                ordered.push(category);
            }
        }
        for category in normalized {
            if !ordered.iter().any(|candidate| candidate == &category) {
                ordered.push(category);
            }
        }
        ordered
    }
}

fn default_apps() -> Vec<LauncherApp> {
    vec![
        app("asset-vault", "Asset Vault", "AssetVault", "Local-first library for AI-generated game assets: import, triage, dedupe, search, export.", "#c9a04e", "AV", RELEASED_TOOLS_CATEGORY, ToolStatus::ComingSoon, None),
        app("palette-forge", "Palette Forge", "PaletteForge", "Extract project palettes, remap assets, audit palette drift, and export engine-agnostic LUT/index textures.", "#d75cff", "PF", RELEASED_TOOLS_CATEGORY, ToolStatus::ComingSoon, None),
        app("batchlapse", "BatchLapse", "batch-lapse", "Batch video timelapse exporter for MP4, WebM, and GitHub-friendly GIFs.", "#5b8def", "BL", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("cutscene-converter", "Cutscene Converter", "CutsceneConverter", "Godot-friendly cutscene video converter for MP4, WebM, and OGV.", "#f06f48", "CC", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("depth-map-ai-generator", "DepthMap AI", "depth-map-generator", "Batch depth-map and WebP generator for local AI image workflows.", "#43b883", "DM", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        with_previous_categories(app("image-to-ascii-3d", "ASCII 3D", "ImageToASCII3D", "Image-to-ASCII converter with optional depth-map driven 3D parallax exports.", "#f0a848", "A3", FUN_STUFF_CATEGORY, ToolStatus::Available, None), &[UNDER_DEVELOPMENT_CATEGORY, RELEASED_TOOLS_CATEGORY]),
        app("image-to-3d", "Image to 3D", "ImageTo3D", "Local image-to-3D workflow for mesh, texture, and 3D asset generation.", "#8c65df", "I3", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("multi-angle-edit", "Multi-Angle Edit", "multi-angle-edit", "Local multi-angle image editor: re-render a photo from a new camera angle with Qwen-Image-Edit + the Multiple-Angles LoRA on your own GPU.", "#b14bff", "MA", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("image-to-splat", "ImageToSplat", "ImageToSplat", "Turn a single image into a 3D Gaussian splat (.spz / .ply) and a textured, game-ready mesh (.glb).", "#55c7f7", "IS", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("splatscape", "SplatScape", "SplatScape", "Portable FPS-style explorer for 3D Gaussian splat scenes with WASD and mouse-look navigation.", "#7adfbb", "SS", UNDER_DEVELOPMENT_CATEGORY, ToolStatus::ComingSoon, None),
        app("painterly-clouds-3d", "Painterly Clouds 3D", "painterly-clouds-3d", "Painterly Three.js cloud scene for stylized skyboxes, wallpapers, and motion art.", "#7fb7ff", "PC", UNDER_DEVELOPMENT_CATEGORY, ToolStatus::ComingSoon, None),
        app("markrush", "MarkRush", "mark-rush", "Fast local Markdown viewer/editor built for huge files and folders.", "#e05d7b", "MR", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("opensplit", "OpenSplit", "open-split", "Multi-pane terminal harness for AI coding agents, shells, and SSH sessions.", "#4fb6d8", "OS", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("seamless-image-edit", "Seamless Image Edit", "SeamlessImageEdit", "Local image tiling and seamless texture prep for game art workflows.", "#d889ff", "SI", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("sprite-atlas-packer", "Sprite Atlas Packer", "sprite-atlas-packer", "Turn loose sprite frames into deterministic TexturePacker-compatible PNG/WebP atlases.", "#39a7ff", "SA", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("neko-animation", "Neko Animation", "neko-animation", "Animate rigged 3D models with a timeline, IK for hands and feet, and pins that hold them in place.", "#ff9ec4", "NA", RELEASED_TOOLS_CATEGORY, ToolStatus::ComingSoon, None),
        app("neko-capture", "Neko Capture", "neko-capture", "Record any URL at an exact pixel size while you interact with it, or capture an app window, straight to MP4.", "#f25f5c", "NC", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("omarchy-audacity", "Omarchy Audacity", "omarchy-audacity", "Audacity for Omarchy: drag the window by its toolbars, starts in under a second, no splash, no network features or tracking.", "#ff6f91", "OA", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("omarchy-cut", "Omarchy Cut", "omarchy-cut", "Timeline video editor for Omarchy that plays and saves Shotcut (MLT) projects, with waveforms, speed, fades, and size/position/rotation.", "#ffd60a", "OC", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("omarchy-vlc", "Omarchy VLC", "omarchy-vlc", "VLC for Omarchy: a title bar to drag it across monitors, H.264 playback, and file drops that open the right file.", "#f58220", "OV", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("venice-media-local", "Venice Media", "venice-media-local", "Local Venice API media workspace for images, video, music, voice, and cleanup.", "#34c6a3", "VM", RELEASED_TOOLS_CATEGORY, ToolStatus::Available, None),
        app("purpleplanet", "PurplePlanet", "PurplePlanet", "Luminous Three.js planet motion art for live wallpapers and screensavers.", "#8c65df", "PP", "Fun Stuff", ToolStatus::Available, Some("https://nekolegends.com/res/projects/purplePlanet/")),
        app("stargaze", "StarGaze", "StarGaze", "Glittering Three.js starfield wallpaper and screensaver with tunable motion.", "#6b7cff", "SG", "Fun Stuff", ToolStatus::Available, Some("https://nekolegends.com/res/projects/starGaze/")),
        app("stained-glass", "Stained Glass", "stained-glass", "Stained glass realism in Three.js: a gothic hall where sunlight or moonlight pours through the windows as coloured shafts, with your own pictures as glass.", "#d94f70", "GL", FUN_STUFF_CATEGORY, ToolStatus::Available, Some("https://nekolegends.com/envs/stained-glass/")),
    ]
}

fn app(
    id: &str,
    name: &str,
    repo: &str,
    description: &str,
    accent: &str,
    icon: &str,
    category: &str,
    status: ToolStatus,
    demo_url: Option<&str>,
) -> LauncherApp {
    LauncherApp {
        id: id.to_string(),
        name: name.to_string(),
        repo: repo.to_string(),
        description: description.to_string(),
        accent: accent.to_string(),
        icon: icon.to_string(),
        category: category.to_string(),
        previous_categories: Vec::new(),
        executable_path: None,
        installed_version: None,
        selected_version: None,
        installed_versions: Vec::new(),
        latest_version: None,
        release_url: None,
        release_checked_at: None,
        release_notes: None,
        release_options: Vec::new(),
        package_preference: PackagePreference::Portable,
        package_path: None,
        demo_url: demo_url.map(str::to_string),
        status,
        visible: true,
    }
}

fn with_previous_categories(mut launcher_app: LauncherApp, categories: &[&str]) -> LauncherApp {
    launcher_app.previous_categories = categories
        .iter()
        .map(|category| category.to_string())
        .collect();
    launcher_app
}

fn app_data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|err| err.to_string())?;
    fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    Ok(dir)
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app_data_dir(app)?.join("settings.json"))
}

fn apps_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app_data_dir(app)?.join("apps.json"))
}

fn tools_catalog_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app_data_dir(app)?.join("tools-catalog.json"))
}

fn capability_provider_catalog_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app_data_dir(app)?.join(CAPABILITY_PROVIDER_CATALOG_FILE))
}

fn shared_neko_legends_dir() -> Result<PathBuf, String> {
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    }
    .ok_or_else(|| "Unable to resolve user data folder.".to_string())?;

    let dir = base.join("NekoLegends");
    fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    Ok(dir)
}

fn agent_api_registry_path() -> Result<PathBuf, String> {
    Ok(shared_neko_legends_dir()?.join(AGENT_API_REGISTRY_FILE))
}

fn read_json_file<T>(path: &Path, fallback: T) -> T
where
    T: for<'de> Deserialize<'de>,
{
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or(fallback),
        Err(_) => fallback,
    }
}

fn write_json_file<T>(path: &Path, value: &T) -> Result<(), String>
where
    T: Serialize,
{
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let raw = serde_json::to_string_pretty(value).map_err(|err| err.to_string())?;
    fs::write(path, raw).map_err(|err| err.to_string())
}

fn write_json_file_atomic<T>(path: &Path, value: &T) -> Result<(), String>
where
    T: Serialize,
{
    let _guard = CAPABILITY_CATALOG_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| "Capability provider catalog write lock is unavailable.".to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let raw = serde_json::to_vec_pretty(value).map_err(|err| err.to_string())?;
    let temp_path = path.with_extension("json.tmp");
    fs::write(&temp_path, raw).map_err(|err| err.to_string())?;
    if let Err(error) = replace_file_atomic(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error.to_string());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file_atomic(source: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(windows)]
fn replace_file_atomic(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    let source = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let moved = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn agent_api_url(bind_address: &str, port: u16) -> String {
    let host = if bind_address == "0.0.0.0" {
        "127.0.0.1"
    } else {
        bind_address
    };
    format!("http://{host}:{port}")
}

fn safe_catalog_agent_api_transport(
    bind_address: &str,
    port: u16,
) -> (Option<String>, Option<String>, Option<String>) {
    let bind_address = bind_address.trim();
    if !matches!(
        bind_address,
        "0.0.0.0" | "127.0.0.1" | "localhost" | "::1" | "[::1]"
    ) {
        return (None, None, None);
    }
    let url = agent_api_url(bind_address, port);
    (
        Some(bind_address.to_string()),
        Some(url.clone()),
        Some(format!("{url}/openapi.json")),
    )
}

fn default_agent_api_entry(
    app_id: &str,
    app_name: &str,
    default_port: u16,
    bind_address: &str,
    note: &str,
) -> AgentApiRegistryEntry {
    let url = agent_api_url(bind_address, default_port);
    AgentApiRegistryEntry {
        app_id: app_id.to_string(),
        app_name: app_name.to_string(),
        default_port,
        bind_address: bind_address.to_string(),
        port: default_port,
        enabled: false,
        url: url.clone(),
        openapi_url: format!("{url}/openapi.json"),
        busy: false,
        active_job_id: None,
        last_seen: None,
        note: Some(note.to_string()),
    }
}

fn default_agent_api_entries() -> Vec<AgentApiRegistryEntry> {
    vec![
        default_agent_api_entry(
            "venice-media-local",
            "Venice Media Local",
            9876,
            "0.0.0.0",
            "Remote-control API with token flow.",
        ),
        default_agent_api_entry(
            "image-to-3d",
            "ImageTo3D",
            17333,
            "127.0.0.1",
            "Local Agent API.",
        ),
        default_agent_api_entry(
            "depth-map-ai-generator",
            "DepthMap AI Generator",
            17334,
            "127.0.0.1",
            "Local Agent API.",
        ),
        default_agent_api_entry(
            "seamless-image-edit",
            "Seamless Image Edit",
            17335,
            "127.0.0.1",
            "Local Agent API.",
        ),
        default_agent_api_entry(
            "batchlapse",
            "BatchLapse",
            17336,
            "127.0.0.1",
            "Local Agent API.",
        ),
        default_agent_api_entry(
            "cutscene-converter",
            "Cutscene Converter",
            17337,
            "127.0.0.1",
            "Local Agent API.",
        ),
        default_agent_api_entry(
            "asset-vault",
            "Asset Vault",
            17338,
            "127.0.0.1",
            "Library/search API.",
        ),
        default_agent_api_entry(
            "multi-angle-edit",
            "Multi-Angle Edit",
            17339,
            "127.0.0.1",
            "Local Agent API.",
        ),
        default_agent_api_entry(
            "image-to-splat",
            "ImageToSplat",
            17340,
            "127.0.0.1",
            "Local Agent API.",
        ),
        default_agent_api_entry(
            "sprite-atlas-packer",
            "Sprite Atlas Packer",
            9877,
            "127.0.0.1",
            "Pack/slice control API.",
        ),
    ]
}

fn read_agent_api_registry() -> Result<AgentApiRegistry, String> {
    let path = agent_api_registry_path()?;
    let fallback = AgentApiRegistry {
        updated_at: Utc::now().to_rfc3339(),
        apps: Vec::new(),
    };
    Ok(read_json_file(&path, fallback))
}

fn merged_agent_api_entries(registry: &AgentApiRegistry) -> Vec<AgentApiRegistryEntry> {
    let mut entries = default_agent_api_entries();

    for saved in &registry.apps {
        if let Some(existing) = entries
            .iter_mut()
            .find(|entry| entry.app_id == saved.app_id)
        {
            let mut merged = saved.clone();
            merged.app_name = if merged.app_name.trim().is_empty() {
                existing.app_name.clone()
            } else {
                merged.app_name
            };
            merged.default_port = existing.default_port;
            merged.bind_address = if merged.bind_address.trim().is_empty() {
                existing.bind_address.clone()
            } else {
                merged.bind_address
            };
            merged.url = agent_api_url(&merged.bind_address, merged.port);
            merged.openapi_url = format!("{}/openapi.json", merged.url);
            if merged.note.is_none() {
                merged.note = existing.note.clone();
            }
            *existing = merged;
        } else {
            entries.push(saved.clone());
        }
    }

    entries.sort_by_key(|entry| entry.default_port);
    entries
}

fn agent_api_conflicts(entries: &[AgentApiRegistryEntry]) -> Vec<AgentApiPortConflict> {
    let mut by_port: BTreeMap<u16, Vec<&AgentApiRegistryEntry>> = BTreeMap::new();
    for entry in entries {
        by_port.entry(entry.port).or_default().push(entry);
    }
    by_port
        .into_iter()
        .filter_map(|(port, matches)| {
            if matches.len() < 2 {
                return None;
            }
            Some(AgentApiPortConflict {
                port,
                app_ids: matches.iter().map(|entry| entry.app_id.clone()).collect(),
                app_names: matches.iter().map(|entry| entry.app_name.clone()).collect(),
            })
        })
        .collect()
}

fn next_available_agent_port(entries: &[AgentApiRegistryEntry]) -> u16 {
    let used = entries.iter().map(|entry| entry.port).collect::<Vec<_>>();
    (17333..=17499)
        .find(|port| !used.contains(port))
        .unwrap_or(17500)
}

fn write_agent_api_registry(
    entries: Vec<AgentApiRegistryEntry>,
) -> Result<AgentApiRegistry, String> {
    let registry = AgentApiRegistry {
        updated_at: Utc::now().to_rfc3339(),
        apps: entries,
    };
    let path = agent_api_registry_path()?;
    with_agent_api_registry_lock(&path, || write_json_file(&path, &registry))?;
    Ok(registry)
}

fn with_agent_api_registry_lock<F>(path: &Path, mut write: F) -> Result<(), String>
where
    F: FnMut() -> Result<(), String>,
{
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let lock_path = path.with_extension("json.lock");
    for _ in 0..3 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(_) => {
                let result = write();
                let _ = fs::remove_file(&lock_path);
                return result;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                let stale = fs::metadata(&lock_path)
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .map(|elapsed| elapsed > Duration::from_secs(2))
                    .unwrap_or(false);
                if stale {
                    let _ = fs::remove_file(&lock_path);
                } else {
                    thread::sleep(Duration::from_millis(100));
                }
            }
            Err(err) => return Err(err.to_string()),
        }
    }
    Err("Agent API registry is busy.".to_string())
}

fn agent_api_dashboard_from(registry: AgentApiRegistry) -> Result<AgentApiDashboard, String> {
    let entries = merged_agent_api_entries(&registry);
    let conflicts = agent_api_conflicts(&entries);
    let next_available_port = next_available_agent_port(&entries);
    Ok(AgentApiDashboard {
        registry_path: agent_api_registry_path()?.to_string_lossy().to_string(),
        updated_at: registry.updated_at,
        apps: entries,
        conflicts,
        next_available_port,
    })
}

fn capability_file_commands() -> Vec<CapabilityFileCommand> {
    vec![
        CapabilityFileCommand {
            action: "status".to_string(),
            capability_id: "app.status.read".to_string(),
            requires_app_id: false,
        },
        CapabilityFileCommand {
            action: "scan".to_string(),
            capability_id: "app.release.scan".to_string(),
            requires_app_id: false,
        },
        CapabilityFileCommand {
            action: "download".to_string(),
            capability_id: "app.install".to_string(),
            requires_app_id: true,
        },
        CapabilityFileCommand {
            action: "update".to_string(),
            capability_id: "app.update".to_string(),
            requires_app_id: true,
        },
        CapabilityFileCommand {
            action: "launch".to_string(),
            capability_id: "app.launch".to_string(),
            requires_app_id: true,
        },
        CapabilityFileCommand {
            action: "openFolder".to_string(),
            capability_id: "app.folder.open".to_string(),
            requires_app_id: true,
        },
    ]
}

fn app_capability(
    id: &str,
    title: &str,
    description: &str,
    tauri_command: &str,
    file_action: Option<&str>,
    requires_app_id: bool,
    side_effects: &[&str],
    risk_class: &str,
    approval_class: &str,
) -> serde_json::Value {
    let mut transports = vec![serde_json::json!({
        "type": "tauri-command",
        "command": tauri_command,
    })];
    if let Some(action) = file_action {
        transports.push(serde_json::json!({
            "type": "file-command",
            "action": action,
        }));
    }
    let input_properties = if requires_app_id {
        serde_json::json!({
            "appId": { "type": "string", "minLength": 1 },
            "version": { "type": "string" },
            "packagePreference": { "enum": ["portable", "installer"] }
        })
    } else {
        serde_json::json!({})
    };
    let required = if requires_app_id {
        serde_json::json!(["appId"])
    } else {
        serde_json::json!([])
    };
    serde_json::json!({
        "id": id,
        "revision": "1",
        "title": title,
        "description": description,
        "inputSchema": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": input_properties,
            "required": required,
            "additionalProperties": false
        },
        "outputSchema": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object"
        },
        "invocation": { "transports": transports },
        "sideEffects": side_effects,
        "riskClass": risk_class,
        "approvalClass": approval_class,
        "progress": { "mode": "none" },
        "cancellation": { "supported": false },
        "artifacts": []
    })
}

fn control_center_capabilities() -> Vec<serde_json::Value> {
    vec![
        app_capability(
            "app.catalog.list",
            "Read app catalog",
            "Read the effective Control Center app catalog and discovery snapshot.",
            "get_capability_provider_catalog",
            None,
            false,
            &["read-local", "write-local"],
            "reversible-local-write",
            "none",
        ),
        app_capability(
            "app.status.read",
            "Read app status",
            "Read catalog, install, version, and update state.",
            "get_state",
            Some("status"),
            false,
            &["read-local", "write-local"],
            "reversible-local-write",
            "none",
        ),
        app_capability(
            "app.release.scan",
            "Scan app releases",
            "Query public GitHub releases and update saved release metadata.",
            "scan_releases",
            Some("scan"),
            false,
            &["network", "write-local"],
            "reversible-local-write",
            "none",
        ),
        app_capability(
            "app.install",
            "Install app release",
            "Download and install a selected public app release.",
            "download_release",
            Some("download"),
            true,
            &[
                "network",
                "write-local",
                "install-software",
                "delete-recoverable",
            ],
            "reversible-local-write",
            "confirm",
        ),
        app_capability(
            "app.update",
            "Update app release",
            "Download and install a newer public app release.",
            "download_release",
            Some("update"),
            true,
            &[
                "network",
                "write-local",
                "install-software",
                "delete-recoverable",
            ],
            "reversible-local-write",
            "confirm",
        ),
        app_capability(
            "app.launch",
            "Launch app",
            "Launch the configured local app artifact.",
            "launch_app",
            Some("launch"),
            true,
            &["launch-process", "terminate-process"],
            "machine-control",
            "confirm",
        ),
        app_capability(
            "app.folder.open",
            "Open app folder",
            "Create when needed and open an app's local install folder.",
            "open_install_folder",
            Some("openFolder"),
            true,
            &["write-local", "launch-process", "machine-control"],
            "machine-control",
            "confirm",
        ),
        app_capability(
            "app.agent-api-launch",
            "Launch app Agent API",
            "Launch an installed app using its Control Center-owned headless Agent API arguments.",
            "launch_agent_api_headless",
            None,
            true,
            &["launch-process", "machine-control"],
            "machine-control",
            "confirm",
        ),
    ]
}

fn capability_catalog_apps(
    catalog_apps: &[LauncherApp],
    installed_apps: &[LauncherApp],
    api_entries: &[AgentApiRegistryEntry],
) -> Vec<CapabilityCatalogApp> {
    let mut app_ids = catalog_apps
        .iter()
        .chain(installed_apps)
        .map(|app| app.id.clone())
        .chain(api_entries.iter().map(|entry| entry.app_id.clone()))
        .collect::<Vec<_>>();
    app_ids.sort();
    app_ids.dedup();

    app_ids
        .into_iter()
        .map(|app_id| {
            let catalog_app = catalog_apps.iter().find(|app| app.id == app_id);
            let installed_app = installed_apps.iter().find(|app| app.id == app_id);
            let api_entry = api_entries.iter().find(|entry| entry.app_id == app_id);
            let app_name = catalog_app
                .map(|app| app.name.clone())
                .or_else(|| installed_app.map(|app| app.name.clone()))
                .or_else(|| api_entry.map(|entry| entry.app_name.clone()))
                .unwrap_or_else(|| app_id.clone());
            let installed = installed_app.is_some_and(app_download_artifact_exists);
            let api_configured = api_entry.is_some_and(|entry| entry.enabled);
            // Registry URLs and timestamps are configuration metadata, not health evidence.
            let api_reachable = false;
            let provider_ready = installed && api_configured && api_reachable;
            let installed_versions = installed_app
                .map(|app| {
                    app.installed_versions
                        .iter()
                        .filter(|version| installed_version_artifact_exists(app, version))
                        .map(|version| version.version.clone())
                        .collect()
                })
                .unwrap_or_default();
            let update_available = installed_app.is_some_and(|app| {
                match (&app.latest_version, &app.installed_version) {
                    (Some(latest), Some(installed)) => is_newer_version(latest, installed),
                    _ => false,
                }
            });
            let (bind_address, url, openapi_url) = api_entry
                .map(|entry| safe_catalog_agent_api_transport(&entry.bind_address, entry.port))
                .unwrap_or((None, None, None));
            CapabilityCatalogApp {
                app_id,
                app_name,
                cataloged: catalog_app.is_some(),
                catalog_status: catalog_app.map(|app| app.status.clone()),
                installed,
                installed_version: installed
                    .then(|| installed_app.and_then(|app| app.installed_version.clone()))
                    .flatten(),
                selected_version: installed
                    .then(|| installed_app.and_then(|app| app.selected_version.clone()))
                    .flatten(),
                installed_versions,
                latest_version: installed_app.and_then(|app| app.latest_version.clone()),
                update_available,
                agent_api_registered: api_entry.is_some(),
                api_configured,
                api_reachable,
                provider_ready,
                agent_api: api_entry.map(|entry| CapabilityCatalogAgentApi {
                    bind_address,
                    port: entry.port,
                    url,
                    openapi_url,
                    busy: entry.busy,
                    active_job_id: entry.active_job_id.clone(),
                    last_seen: entry.last_seen.clone(),
                    reachability_checked_at: None,
                }),
            }
        })
        .collect()
}

fn build_capability_provider_catalog(
    build_version: &str,
    effective_catalog: &ToolsCatalog,
    apps: &[LauncherApp],
    registry: &AgentApiRegistry,
) -> CapabilityProviderCatalog {
    let api_entries = merged_agent_api_entries(registry);
    CapabilityProviderCatalog {
        schema_version: CAPABILITY_PROVIDER_SCHEMA_VERSION.to_string(),
        catalog_kind: "capability-provider-catalog.v1".to_string(),
        generated_at: Utc::now().to_rfc3339(),
        provider: CapabilityCatalogProvider {
            id: "neko-legends-control-center".to_string(),
            display_name: "Neko Legends Control Center".to_string(),
            version: build_version.to_string(),
            kind: "desktop-control-center".to_string(),
        },
        sources: CapabilityCatalogSources {
            effective_catalog: CapabilityCatalogVersionedSource {
                source_id: "control-center.effective-catalog".to_string(),
                relative_name: "tools-catalog.json".to_string(),
                version: Some(effective_catalog.catalog_version.to_string()),
                updated_at: effective_catalog.updated_at.clone(),
            },
            agent_api_registry: CapabilityCatalogVersionedSource {
                source_id: "neko-legends.agent-api-registry".to_string(),
                relative_name: AGENT_API_REGISTRY_FILE.to_string(),
                version: None,
                updated_at: Some(registry.updated_at.clone()),
            },
            agent_control: CapabilityCatalogAgentControlSource {
                source_id: "control-center.agent-control".to_string(),
                relative_name: "agent-control".to_string(),
                configured: false,
                reachable: false,
                available: false,
            },
        },
        apps: capability_catalog_apps(&effective_catalog.tools, apps, &api_entries),
        file_commands: capability_file_commands(),
        capabilities: control_center_capabilities(),
    }
}

fn write_capability_provider_catalog(
    app: &AppHandle,
    apps: &[LauncherApp],
) -> Result<CapabilityProviderCatalog, String> {
    let effective_catalog = read_effective_tools_catalog(app);
    let registry = read_agent_api_registry()?;
    let catalog = build_capability_provider_catalog(
        &app.package_info().version.to_string(),
        &effective_catalog,
        apps,
        &registry,
    );
    write_json_file_atomic(&capability_provider_catalog_path(app)?, &catalog)?;
    Ok(catalog)
}

fn write_capability_provider_catalog_best_effort(app: &AppHandle, apps: &[LauncherApp]) {
    if let Err(error) = write_capability_provider_catalog(app, apps) {
        eprintln!("Failed to write capability provider catalog: {error}");
    }
}

/// Version of the list in `default_apps()`. Keep it equal to `catalogVersion` in
/// catalog/tools.json: a hosted or cached catalog with a lower number is older than this
/// build and is ignored.
const BUILTIN_CATALOG_VERSION: u32 = 32;

fn builtin_tools_catalog() -> ToolsCatalog {
    ToolsCatalog {
        catalog_version: BUILTIN_CATALOG_VERSION,
        updated_at: Some("built-in".to_string()),
        tools: default_apps(),
    }
}

fn clean_catalog_id(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty()
        || !value.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '-' || character == '_'
        })
    {
        return None;
    }
    Some(value)
}

fn clean_catalog_repo(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_matches('/');
    let repo = trimmed
        .strip_prefix(&format!("{}/", GITHUB_OWNER))
        .unwrap_or(trimmed)
        .trim();
    if repo.is_empty()
        || repo.contains('/')
        || repo.contains('\\')
        || repo.contains("..")
        || !repo.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
    {
        return None;
    }
    Some(repo.to_string())
}

fn clean_optional_https_url(value: Option<String>) -> Option<String> {
    value
        .map(|url| url.trim().to_string())
        .filter(|url| url.starts_with("https://"))
}

fn clean_hex_color(value: &str, fallback: &str) -> String {
    let value = value.trim();
    if value.len() == 7
        && value.starts_with('#')
        && value
            .chars()
            .skip(1)
            .all(|character| character.is_ascii_hexdigit())
    {
        value.to_string()
    } else {
        fallback.to_string()
    }
}

fn default_category_if_empty(value: &str) -> String {
    clean_category_label(value)
}

fn clean_catalog_tool(mut launcher_app: LauncherApp) -> Option<LauncherApp> {
    launcher_app.id = clean_catalog_id(&launcher_app.id)?;
    launcher_app.repo = clean_catalog_repo(&launcher_app.repo)?;
    launcher_app.name = launcher_app.name.trim().to_string();
    if launcher_app.name.is_empty() {
        launcher_app.name = launcher_app.repo.clone();
    }
    launcher_app.description = launcher_app.description.trim().to_string();
    if launcher_app.description.is_empty() {
        launcher_app.description = "Neko Legends tool.".to_string();
    }
    launcher_app.accent = clean_hex_color(&launcher_app.accent, "#ff6a00");
    launcher_app.icon = launcher_app.icon.trim().chars().take(4).collect();
    if launcher_app.icon.is_empty() {
        launcher_app.icon = launcher_app
            .name
            .chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .take(2)
            .collect::<String>()
            .to_ascii_uppercase();
    }
    launcher_app.category = default_category_if_empty(&launcher_app.category);
    normalize_development_status(&mut launcher_app);
    launcher_app.demo_url = clean_optional_https_url(launcher_app.demo_url);
    launcher_app.executable_path = None;
    launcher_app.installed_version = None;
    launcher_app.selected_version = None;
    launcher_app.installed_versions = Vec::new();
    launcher_app.latest_version = None;
    launcher_app.release_url = None;
    launcher_app.release_checked_at = None;
    launcher_app.release_notes = None;
    launcher_app.release_options = Vec::new();
    launcher_app.package_path = None;
    Some(launcher_app)
}

fn clean_tools_catalog(catalog: ToolsCatalog) -> Result<ToolsCatalog, String> {
    let mut tools = Vec::new();
    for launcher_app in catalog.tools {
        if let Some(launcher_app) = clean_catalog_tool(launcher_app) {
            if !tools
                .iter()
                .any(|existing: &LauncherApp| existing.id == launcher_app.id)
            {
                tools.push(launcher_app);
            }
        }
    }
    if tools.is_empty() {
        return Err("Tools catalog did not include any usable tools.".to_string());
    }
    Ok(ToolsCatalog {
        catalog_version: catalog.catalog_version,
        updated_at: catalog.updated_at,
        tools,
    })
}

fn read_tools_catalog(app: &AppHandle) -> ToolsCatalog {
    let fallback = builtin_tools_catalog();
    let catalog = tools_catalog_path(app)
        .map(|path| read_json_file(&path, fallback.clone()))
        .unwrap_or(fallback.clone());
    match clean_tools_catalog(catalog) {
        Ok(catalog) if catalog.catalog_version >= fallback.catalog_version => catalog,
        _ => fallback,
    }
}

fn read_local_tools_catalog() -> Option<ToolsCatalog> {
    let manifest_catalog = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("catalog")
        .join("tools.json");
    let mut candidates = vec![manifest_catalog];

    if let Ok(current_dir) = std::env::current_dir() {
        candidates.push(current_dir.join("catalog").join("tools.json"));
        candidates.push(current_dir.join("..").join("catalog").join("tools.json"));
    }

    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            candidates.push(exe_dir.join("catalog").join("tools.json"));
            candidates.push(exe_dir.join("..").join("catalog").join("tools.json"));
            candidates.push(
                exe_dir
                    .join("..")
                    .join("..")
                    .join("catalog")
                    .join("tools.json"),
            );
        }
    }

    for candidate in candidates {
        if !candidate.exists() {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&candidate) {
            if let Ok(catalog) = serde_json::from_str::<ToolsCatalog>(&raw) {
                if let Ok(catalog) = clean_tools_catalog(catalog) {
                    return Some(catalog);
                }
            }
        }
    }

    None
}

fn read_effective_tools_catalog(app: &AppHandle) -> ToolsCatalog {
    let settings = read_settings(app);
    if settings.use_remote_catalog {
        read_tools_catalog(app)
    } else {
        read_local_tools_catalog().unwrap_or_else(builtin_tools_catalog)
    }
}

fn read_settings(app: &AppHandle) -> AppSettings {
    let mut settings = settings_path(app)
        .map(|path| read_json_file(&path, AppSettings::default()))
        .unwrap_or_default();
    if settings.theme == "eva-dark" {
        settings.theme = "neko-tron".to_string();
    }
    settings.categories = normalize_categories(settings.categories);
    settings
}

fn read_apps(app: &AppHandle) -> Vec<LauncherApp> {
    let saved = apps_path(app)
        .map(|path| read_json_file(&path, Vec::<LauncherApp>::new()))
        .unwrap_or_default();
    let mut apps = merge_catalog_apps(saved, read_effective_tools_catalog(app).tools);
    auto_detect_installed_apps(&mut apps);
    apps
}

fn merge_catalog_apps(saved: Vec<LauncherApp>, defaults: Vec<LauncherApp>) -> Vec<LauncherApp> {
    let mut merged = Vec::new();

    for saved_app in saved {
        if let Some(default_app) = defaults
            .iter()
            .find(|candidate| candidate.id == saved_app.id)
        {
            let mut app = default_app.clone();
            app.executable_path = saved_app.executable_path;
            app.installed_version = saved_app.installed_version;
            app.selected_version = saved_app.selected_version;
            app.installed_versions = saved_app.installed_versions;
            app.latest_version = saved_app.latest_version;
            app.release_url = saved_app.release_url;
            app.release_checked_at = saved_app.release_checked_at;
            app.release_notes = saved_app.release_notes;
            app.release_options = saved_app.release_options;
            app.package_preference = saved_app.package_preference;
            app.package_path = saved_app.package_path;
            app.visible = saved_app.visible;
            if !saved_app.category.trim().is_empty() {
                let saved_category = clean_category_label(&saved_app.category);
                let is_previous_catalog_category = app
                    .previous_categories
                    .iter()
                    .any(|category| clean_category_label(category) == saved_category);
                // "Under Development" is where the catalog parks unreleased apps, not a
                // place the user chose: once the catalog moves the app out, follow it.
                let left_development = is_under_development_category(&saved_category)
                    && !is_under_development_category(&app.category);
                if !is_previous_catalog_category && !left_development {
                    app.category = saved_category;
                }
            }
            if has_public_release(&app) {
                promote_released_app(&mut app);
            } else {
                normalize_development_status(&mut app);
            }
            if is_coming_soon_app(&app) {
                clear_coming_soon_release_state(&mut app);
            }
            normalize_install_state(&mut app);
            merged.push(app);
        }
    }

    for mut default_app in defaults {
        if !merged
            .iter()
            .any(|candidate| candidate.id == default_app.id)
        {
            normalize_development_status(&mut default_app);
            if is_coming_soon_app(&default_app) {
                clear_coming_soon_release_state(&mut default_app);
            }
            normalize_install_state(&mut default_app);
            merged.push(default_app);
        }
    }

    merged
}

fn save_apps(app: &AppHandle, apps: &[LauncherApp]) -> Result<(), String> {
    let path = apps_path(app)?;
    write_json_file(&path, &apps)?;
    write_capability_provider_catalog_best_effort(app, apps);
    Ok(())
}

#[derive(Debug, Clone)]
struct DetectedInstall {
    executable_path: Option<PathBuf>,
    package_path: Option<PathBuf>,
    version: Option<String>,
}

fn auto_detect_installed_apps(apps: &mut [LauncherApp]) {
    for launcher_app in apps.iter_mut() {
        if app_download_artifact_exists(launcher_app) {
            continue;
        }
        if let Some(install) =
            detect_local_install(launcher_app).or_else(|| detect_installed_app(launcher_app))
        {
            let detected_version = install.version.clone();
            if let Some(executable_path) = install.executable_path {
                launcher_app.executable_path = Some(executable_path.to_string_lossy().to_string());
            }
            if let Some(package_path) = install.package_path {
                launcher_app.package_path = Some(package_path.to_string_lossy().to_string());
            }
            if let Some(version) = detected_version {
                launcher_app.installed_version = Some(version.clone());
                let executable_path = launcher_app.executable_path.clone().map(PathBuf::from);
                let package_path = launcher_app.package_path.clone().map(PathBuf::from);
                add_installed_version(
                    launcher_app,
                    version,
                    executable_path.as_deref(),
                    package_path.as_deref(),
                );
            }
        }
    }
}

fn path_option_exists(path: &Option<String>) -> bool {
    path.as_deref().is_some_and(|path| Path::new(path).exists())
}

fn app_download_artifact_exists(launcher_app: &LauncherApp) -> bool {
    if launcher_app.demo_url.is_some() {
        path_option_exists(&launcher_app.package_path)
    } else {
        path_option_exists(&launcher_app.executable_path)
    }
}

fn installed_version_artifact_exists(
    launcher_app: &LauncherApp,
    installed_version: &InstalledVersion,
) -> bool {
    if launcher_app.demo_url.is_some() {
        path_option_exists(&installed_version.package_path)
    } else {
        path_option_exists(&installed_version.executable_path)
    }
}

fn apply_installed_version(launcher_app: &mut LauncherApp, installed_version: &InstalledVersion) {
    launcher_app.installed_version = Some(installed_version.version.clone());
    launcher_app.executable_path = installed_version.executable_path.clone();
    launcher_app.package_path = installed_version.package_path.clone();
}

fn add_installed_version(
    launcher_app: &mut LauncherApp,
    version: String,
    executable_path: Option<&Path>,
    package_path: Option<&Path>,
) {
    launcher_app
        .installed_versions
        .retain(|installed| installed.version != version);
    launcher_app.installed_versions.insert(
        0,
        InstalledVersion {
            version,
            executable_path: executable_path.map(|path| path.to_string_lossy().to_string()),
            package_path: package_path.map(|path| path.to_string_lossy().to_string()),
            installed_at: Utc::now().to_rfc3339(),
        },
    );
}

fn manual_version_label(launcher_app: &LauncherApp, path: &Path) -> String {
    if let Some(existing) = launcher_app.installed_versions.iter().find(|installed| {
        installed
            .executable_path
            .as_deref()
            .is_some_and(|existing_path| Path::new(existing_path) == path)
    }) {
        return existing.version.clone();
    }

    let name = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|value| value.to_str())
        .filter(|value| !value.trim().is_empty())
        .or_else(|| path.file_stem().and_then(|value| value.to_str()))
        .unwrap_or("Portable");
    let base = format!("Custom: {name}");
    if !launcher_app
        .installed_versions
        .iter()
        .any(|installed| installed.version == base)
    {
        return base;
    }

    (2..)
        .map(|suffix| format!("{base} ({suffix})"))
        .find(|candidate| {
            !launcher_app
                .installed_versions
                .iter()
                .any(|installed| installed.version == *candidate)
        })
        .unwrap_or(base)
}

fn normalize_install_state(launcher_app: &mut LauncherApp) {
    let demo_app = launcher_app.demo_url.is_some();
    launcher_app.installed_versions.retain(|installed| {
        if demo_app {
            path_option_exists(&installed.package_path)
        } else {
            path_option_exists(&installed.executable_path)
        }
    });

    if let Some(installed_version) = launcher_app.installed_version.clone() {
        if app_download_artifact_exists(launcher_app)
            && !launcher_app
                .installed_versions
                .iter()
                .any(|installed| installed.version == installed_version)
        {
            let executable_path = launcher_app.executable_path.clone().map(PathBuf::from);
            let package_path = launcher_app.package_path.clone().map(PathBuf::from);
            add_installed_version(
                launcher_app,
                installed_version,
                executable_path.as_deref(),
                package_path.as_deref(),
            );
        }
    }

    let preferred_version = launcher_app
        .selected_version
        .as_ref()
        .or(launcher_app.installed_version.as_ref())
        .cloned();
    let selected_install = preferred_version
        .as_deref()
        .and_then(|version| {
            launcher_app
                .installed_versions
                .iter()
                .find(|installed| installed.version == version)
                .cloned()
        })
        .or_else(|| launcher_app.installed_versions.first().cloned());

    if let Some(installed) = selected_install {
        apply_installed_version(launcher_app, &installed);
    }

    if launcher_app.installed_versions.len() > MAX_INSTALLED_APP_VERSIONS {
        launcher_app
            .installed_versions
            .truncate(MAX_INSTALLED_APP_VERSIONS);
    }
}

fn select_installed_version(launcher_app: &mut LauncherApp, version: &str) -> Result<(), String> {
    let installed = launcher_app
        .installed_versions
        .iter()
        .find(|installed| installed.version == version)
        .cloned()
        .ok_or_else(|| "Selected version is not downloaded yet.".to_string())?;
    if !installed_version_artifact_exists(launcher_app, &installed) {
        return Err("Selected version is no longer on disk.".to_string());
    }
    apply_installed_version(launcher_app, &installed);
    launcher_app.selected_version = Some(version.to_string());
    Ok(())
}

fn detect_local_install(launcher_app: &LauncherApp) -> Option<DetectedInstall> {
    let root = default_install_dir().ok()?.join(&launcher_app.id);
    if !root.exists() {
        return None;
    }

    if launcher_app.demo_url.is_some() {
        let package_path = find_best_package_archive(&root, &launcher_app.id, &launcher_app.repo)
            .ok()
            .flatten()?;
        return Some(DetectedInstall {
            version: version_from_install_path(&root, &package_path),
            executable_path: None,
            package_path: Some(package_path),
        });
    }

    let launch_path = find_best_launch_path(
        &root,
        &launcher_app.id,
        &launcher_app.repo,
        &launcher_app.name,
    )
    .ok()
    .flatten()?;
    cleanup_redundant_archives_near_launch_path(&launch_path);

    Some(DetectedInstall {
        version: version_from_install_path(&root, &launch_path),
        executable_path: Some(launch_path),
        package_path: None,
    })
}

fn version_from_install_path(root: &Path, launch_path: &Path) -> Option<String> {
    let relative = launch_path.parent()?.strip_prefix(root).ok()?;
    relative
        .components()
        .next()
        .and_then(|component| component.as_os_str().to_str())
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
}

#[cfg(not(windows))]
fn detect_installed_app(_launcher_app: &LauncherApp) -> Option<DetectedInstall> {
    None
}

#[cfg(windows)]
fn detect_installed_app(launcher_app: &LauncherApp) -> Option<DetectedInstall> {
    let hives = [
        (
            RegKey::predef(HKEY_CURRENT_USER),
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        ),
        (
            RegKey::predef(HKEY_LOCAL_MACHINE),
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        ),
        (
            RegKey::predef(HKEY_LOCAL_MACHINE),
            "Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        ),
    ];

    for (hive, uninstall_path) in hives {
        let Ok(uninstall_root) = hive.open_subkey(uninstall_path) else {
            continue;
        };

        for subkey_name in uninstall_root.enum_keys().flatten() {
            let Ok(app_key) = uninstall_root.open_subkey(subkey_name) else {
                continue;
            };
            let display_name: String = app_key.get_value("DisplayName").unwrap_or_default();
            if registry_display_name_matches_app(&display_name, launcher_app) {
                if let Some(install) = detected_install_from_registry_key(&app_key, launcher_app) {
                    return Some(install);
                }
            }
        }
    }

    None
}

#[cfg(windows)]
fn detected_install_from_registry_key(
    key: &RegKey,
    launcher_app: &LauncherApp,
) -> Option<DetectedInstall> {
    let version = key
        .get_value::<String, _>("DisplayVersion")
        .ok()
        .filter(|value| !value.trim().is_empty());

    for candidate in registry_executable_candidates(key, launcher_app) {
        if candidate.exists() {
            return Some(DetectedInstall {
                executable_path: Some(candidate),
                package_path: None,
                version,
            });
        }
    }

    None
}

#[cfg(windows)]
fn registry_executable_candidates(key: &RegKey, launcher_app: &LauncherApp) -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Ok(value) = key.get_value::<String, _>("DisplayIcon") {
        if let Some(path) = command_path_from_registry_value(&value) {
            if is_launchable_executable_path(&path) {
                candidates.push(path);
            }
        }
    }

    if let Ok(install_location) = key.get_value::<String, _>("InstallLocation") {
        if let Some(path) = command_path_from_registry_value(&install_location) {
            if is_launchable_executable_path(&path) {
                candidates.push(path);
            } else {
                candidates.extend(
                    expected_executable_names(launcher_app)
                        .into_iter()
                        .map(|name| path.join(name)),
                );
                if let Ok(Some(best)) = find_best_executable(
                    &path,
                    &launcher_app.id,
                    &launcher_app.repo,
                    &launcher_app.name,
                ) {
                    candidates.push(best);
                }
            }
        }
    }

    if let Ok(value) = key.get_value::<String, _>("UninstallString") {
        if let Some(path) = command_path_from_registry_value(&value) {
            if let Some(parent) = path.parent() {
                candidates.extend(
                    expected_executable_names(launcher_app)
                        .into_iter()
                        .map(|name| parent.join(name)),
                );
                if let Ok(Some(best)) = find_best_executable(
                    parent,
                    &launcher_app.id,
                    &launcher_app.repo,
                    &launcher_app.name,
                ) {
                    candidates.push(best);
                }
            }
        }
    }

    candidates
}

#[cfg(windows)]
fn registry_display_name_matches_app(display_name: &str, launcher_app: &LauncherApp) -> bool {
    let display_name = normalized_install_name(display_name);
    app_install_name_aliases(launcher_app)
        .into_iter()
        .any(|alias| normalized_install_name(&alias) == display_name)
}

#[cfg(windows)]
fn app_install_name_aliases(launcher_app: &LauncherApp) -> Vec<String> {
    let mut aliases = vec![
        launcher_app.name.clone(),
        launcher_app.repo.clone(),
        launcher_app.id.clone(),
    ];
    if launcher_app.id == VENICE_MEDIA_LOCAL_ID {
        aliases.push(VENICE_MEDIA_LOCAL_DISPLAY_NAME.to_string());
    }
    // Some apps ship under a productName that differs from id/repo/name and is
    // what the NSIS installer registers as DisplayName. Add those so registry
    // detection matches the real install. Keep in sync with
    // executable_name_overrides, which covers the portable-exe name for the
    // same apps.
    match launcher_app.id.as_str() {
        "depth-map-ai-generator" => aliases.push("DepthMap AI Generator".to_string()),
        _ => {}
    }
    aliases
}

/// Explicit executable filenames for apps whose built binary name diverges from
/// what [`expected_executable_names`] would derive from id/repo/name. Keyed by
/// `app_id`. The values are the exact on-disk filenames (case-insensitive on
/// Windows). Add an entry whenever an app's `productName` (which Tauri uses for
/// the built exe) doesn't line up with its id/repo/name.
#[cfg(windows)]
fn executable_name_overrides(app_id: &str) -> Vec<String> {
    match app_id {
        // productName "DepthMap AI Generator" -> exe "DepthMap AI Generator.exe".
        // Neither id ("depth-map-ai-generator") nor repo ("depth-map-generator")
        // nor display name ("DepthMap AI") matches the built binary, so the
        // heuristic below would never find it. Pin it explicitly.
        "depth-map-ai-generator" => vec!["DepthMap AI Generator.exe".to_string()],
        _ => Vec::new(),
    }
}

#[cfg(windows)]
fn expected_executable_names(launcher_app: &LauncherApp) -> Vec<String> {
    let mut names = vec![
        format!("{}.exe", launcher_app.id.to_ascii_lowercase()),
        format!("{}.exe", launcher_app.repo.to_ascii_lowercase()),
        format!("{}.exe", normalized_install_name(&launcher_app.repo)),
        format!("{}.exe", normalized_install_name(&launcher_app.name)),
    ];
    names.extend(executable_name_overrides(&launcher_app.id));
    names.sort();
    names.dedup();
    names
}

/// File extension of a directly runnable app binary on this platform.
#[cfg(windows)]
const NATIVE_EXECUTABLE_EXTENSION: &str = "exe";
#[cfg(not(windows))]
const NATIVE_EXECUTABLE_EXTENSION: &str = "AppImage";

fn has_native_executable_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(NATIVE_EXECUTABLE_EXTENSION))
}

/// True for a file that can be started directly on this platform: an `.exe`
/// on Windows; an `.AppImage`, or an extensionless file with an execute bit
/// (e.g. a binary unpacked from a Linux zip), elsewhere.
fn is_native_executable_file(path: &Path) -> bool {
    if has_native_executable_extension(path) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.extension().is_none() {
            return fs::metadata(path)
                .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                .unwrap_or(false);
        }
    }
    false
}

/// Downloaded AppImages arrive without an execute bit; add it.
#[cfg(unix)]
fn mark_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path).map_err(|err| err.to_string())?.permissions();
    permissions.set_mode(permissions.mode() | 0o755);
    fs::set_permissions(path, permissions).map_err(|err| err.to_string())
}

#[cfg(not(unix))]
fn mark_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Builds the command that starts a native app. AppImages need FUSE 2 to
/// mount themselves; when it is missing (common on Arch/Omarchy) ask the
/// AppImage runtime to extract and run instead.
/// Opens a file, folder or URL with the desktop's default handler.
fn open_external(target: impl AsRef<std::ffi::OsStr>) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some() {
        // Inside an AppImage, run xdg-open with the AppImage's bundled-library
        // environment removed so the browser/file manager uses system libraries.
        let mut command = Command::new("xdg-open");
        command
            .arg(target.as_ref())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        strip_appimage_environment(&mut command);
        return command.spawn().map(|_| ()).map_err(|err| err.to_string());
    }
    open::that(target.as_ref()).map_err(|err| err.to_string())
}

/// When the Control Center itself runs as an AppImage, its runtime points
/// LD_LIBRARY_PATH, PYTHONHOME, GTK/GIO module paths, XDG_DATA_DIRS etc. into
/// its own mount and forces GDK_BACKEND=x11. Child processes must not inherit
/// that: drop every variable that points into $APPDIR (keeping the other
/// entries of path lists) plus the AppImage bookkeeping variables.
fn strip_appimage_environment(command: &mut Command) {
    let Some(appdir) = std::env::var_os("APPDIR") else {
        return;
    };
    let appdir = appdir.to_string_lossy().trim_end_matches('/').to_string();
    if appdir.is_empty() {
        return;
    }
    for (key, value) in std::env::vars_os() {
        let value = value.to_string_lossy().to_string();
        if !value.contains(&appdir) {
            continue;
        }
        let kept: Vec<&str> = value
            .split(':')
            .filter(|entry| !entry.is_empty() && !entry.starts_with(&appdir))
            .collect();
        if kept.is_empty() {
            command.env_remove(&key);
        } else {
            command.env(&key, kept.join(":"));
        }
    }
    for key in ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "PYTHONDONTWRITEBYTECODE"] {
        command.env_remove(key);
    }
    if std::env::var("GDK_BACKEND").as_deref() == Ok("x11") {
        command.env_remove("GDK_BACKEND");
    }
    // The AppImage GTK hook pins GTK_THEME for itself; let children use the desktop's.
    command.env_remove("GTK_THEME");
}

fn native_app_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    strip_appimage_environment(&mut command);
    if cfg!(target_os = "linux")
        && path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("appimage"))
        && !Path::new("/usr/lib/libfuse.so.2").exists()
    {
        command.env("APPIMAGE_EXTRACT_AND_RUN", "1");
    }
    if let Some(parent) = path.parent() {
        command.current_dir(parent);
    }
    command
}

fn is_launchable_executable_path(path: &Path) -> bool {
    if !is_native_executable_file(path) {
        return false;
    }
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    !(name.contains("setup")
        || name.contains("installer")
        || name.contains("uninstall")
        || name.contains("update"))
}

#[cfg(windows)]
fn normalized_install_name(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(|character| character.to_lowercase())
        .collect()
}

#[cfg(windows)]
fn command_path_from_registry_value(value: &str) -> Option<PathBuf> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let command = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split_once('"')
            .map(|(path, _)| path)
            .unwrap_or(rest)
            .trim()
            .to_string()
    } else {
        trimmed
            .split_once(".exe")
            .map(|(path, _)| format!("{path}.exe"))
            .unwrap_or_else(|| trimmed.split(',').next().unwrap_or(trimmed).to_string())
            .trim()
            .to_string()
    };

    let command = command.trim_matches('"');
    if command.is_empty() {
        None
    } else {
        Some(PathBuf::from(command))
    }
}

/// Linux/macOS builds live in read-only system folders (e.g. /usr/bin), so
/// downloaded apps go to the per-user data folder instead of beside the exe.
#[cfg(not(windows))]
fn default_install_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share"))
        })
        .ok_or_else(|| "Unable to resolve user data folder.".to_string())?;
    let apps_dir = base.join("NekoLegends").join("apps");
    fs::create_dir_all(&apps_dir).map_err(|err| err.to_string())?;
    Ok(apps_dir)
}

fn platform_label() -> &'static str {
    if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    }
}

#[cfg(windows)]
fn default_install_dir() -> Result<PathBuf, String> {
    let exe_path = std::env::current_exe().map_err(|err| err.to_string())?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "Could not locate launcher folder".to_string())?;
    let apps_dir = exe_dir.join("apps");
    fs::create_dir_all(&apps_dir).map_err(|err| err.to_string())?;
    Ok(apps_dir)
}

fn safe_file_segment(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|character| match character {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();
    let trimmed = sanitized.trim_matches([' ', '.']);
    if trimmed.is_empty() {
        "download".to_string()
    } else {
        trimmed.to_string()
    }
}

fn stable_portable_exe_path(launcher_app: &LauncherApp, target_dir: &Path) -> PathBuf {
    target_dir.join(format!(
        "{}.{}",
        safe_file_segment(&launcher_app.repo),
        NATIVE_EXECUTABLE_EXTENSION
    ))
}

fn move_portable_exe_to_stable_name(
    source_path: &Path,
    stable_path: &Path,
) -> Result<PathBuf, String> {
    if source_path == stable_path {
        return Ok(source_path.to_path_buf());
    }
    if stable_path.exists() {
        fs::remove_file(stable_path).map_err(|err| err.to_string())?;
    }
    match fs::rename(source_path, stable_path) {
        Ok(()) => Ok(stable_path.to_path_buf()),
        Err(_) => {
            fs::copy(source_path, stable_path).map_err(|err| err.to_string())?;
            fs::remove_file(source_path).map_err(|err| err.to_string())?;
            Ok(stable_path.to_path_buf())
        }
    }
}

fn prune_installed_versions(
    launcher_app: &mut LauncherApp,
    previous_version: Option<String>,
    new_version: &str,
) -> Result<(), String> {
    let mut keep_versions = vec![new_version.to_string()];
    if let Some(previous_version) = previous_version {
        if !previous_version.trim().is_empty() && previous_version != new_version {
            keep_versions.push(previous_version);
        }
    }

    launcher_app.installed_versions.retain(|installed| {
        keep_versions
            .iter()
            .any(|version| version == &installed.version)
    });
    launcher_app
        .installed_versions
        .truncate(MAX_INSTALLED_APP_VERSIONS);

    let root = default_install_dir()?.join(&launcher_app.id);
    if root.exists() {
        let keep_dirs: Vec<String> = keep_versions
            .iter()
            .map(|version| safe_file_segment(version))
            .collect();
        for entry in fs::read_dir(&root).map_err(|err| err.to_string())? {
            let entry = entry.map_err(|err| err.to_string())?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let folder_name = entry.file_name().to_string_lossy().to_string();
            if !keep_dirs.iter().any(|keep| keep == &folder_name) {
                fs::remove_dir_all(&path).map_err(|err| err.to_string())?;
            }
        }
    }

    if let Some(selected_version) = launcher_app.selected_version.clone() {
        if !launcher_app
            .installed_versions
            .iter()
            .any(|installed| installed.version == selected_version)
        {
            launcher_app.selected_version = None;
        }
    }

    Ok(())
}

fn is_installer_asset_name(name: &str) -> bool {
    name.ends_with(".msi") || name.contains("setup") || name.contains("installer")
}

#[cfg(windows)]
fn is_portable_asset_name(name: &str) -> bool {
    name.ends_with(".zip")
        || name.contains("portable")
        || name.contains("standalone")
        || (name.ends_with(".exe") && !is_installer_asset_name(name))
}

/// Linux: AppImages are the portable format; a zip is only accepted when its
/// name says it is a Linux build. There is no installer format the launcher
/// can drive here, so Installer preference finds nothing.
#[cfg(not(windows))]
fn release_asset_score(
    asset: &GitHubReleaseAsset,
    package_preference: &PackagePreference,
    platform_neutral_zip: bool,
) -> i32 {
    let name = asset.name.to_ascii_lowercase();
    let is_linux_named = name.contains("linux");
    if name.ends_with(".sig")
        || name.ends_with(".sha256")
        || name.ends_with(".sha512")
        || name.ends_with(".blockmap")
        || name.ends_with(".exe")
        || name.ends_with(".msi")
        || name.ends_with(".dmg")
        || name.contains("darwin")
        || name.contains("macos")
    {
        return -100;
    }
    let mut score = match package_preference {
        PackagePreference::Portable => {
            if name.ends_with(".appimage") {
                100
            } else if name.ends_with(".zip") && is_linux_named {
                60
            } else if name.ends_with(".zip") && platform_neutral_zip && !name.contains("win") {
                // Web wallpaper packages (HTML/JS) are the same on every OS.
                30
            } else {
                return -100;
            }
        }
        PackagePreference::Installer => return -100,
    };
    if is_linux_named {
        score += 10;
    }
    if name.contains("x86_64") || name.contains("amd64") || name.contains("x64") {
        score += 15;
    }
    if name.contains("aarch64") || name.contains("arm64") {
        score -= 60;
    }
    score
}

#[cfg(windows)]
fn release_asset_score(
    asset: &GitHubReleaseAsset,
    package_preference: &PackagePreference,
    _platform_neutral_zip: bool,
) -> i32 {
    let name = asset.name.to_ascii_lowercase();
    if name.ends_with(".blockmap")
        || name.ends_with(".sig")
        || name.ends_with(".sha256")
        || name.ends_with(".sha512")
        || name.ends_with(".dmg")
        || name.ends_with(".appimage")
        || name.ends_with(".deb")
        || name.ends_with(".rpm")
        || name.contains("linux")
        || name.contains("mac")
        || name.contains("darwin")
    {
        return -100;
    }

    let mut score = 0;

    match package_preference {
        PackagePreference::Portable => {
            if !is_portable_asset_name(&name) {
                return -100;
            }
            if name.ends_with(".exe") {
                score += 80;
            }
            if name.ends_with(".zip") {
                score += 65;
            }
            if name.contains("portable") {
                score += 40;
            }
            if name.contains("standalone") {
                score += 35;
            }
            if is_installer_asset_name(&name) {
                score -= 120;
            }
        }
        PackagePreference::Installer => {
            if !is_installer_asset_name(&name) {
                return -100;
            }
            if name.ends_with(".msi") {
                score += 80;
            }
            if name.contains("setup") || name.contains("installer") {
                score += 70;
            }
            if name.ends_with(".exe") {
                score += 45;
            }
        }
    }

    if name.contains("win") || name.contains("windows") {
        score += 25;
    }
    if name.contains("x64") || name.contains("amd64") {
        score += 15;
    }
    score
}

/// `platform_neutral_zip`: the app ships a web package (wallpaper/demo apps), so
/// a plain .zip is usable on any OS.
fn best_release_asset<'a>(
    release: &'a GitHubRelease,
    package_preference: &PackagePreference,
    platform_neutral_zip: bool,
) -> Option<&'a GitHubReleaseAsset> {
    release
        .assets
        .iter()
        .filter(|asset| !asset.browser_download_url.trim().is_empty())
        .max_by_key(|asset| release_asset_score(asset, package_preference, platform_neutral_zip))
        .filter(|asset| release_asset_score(asset, package_preference, platform_neutral_zip) > 0)
}

fn control_center_asset_score(asset: &GitHubReleaseAsset) -> i32 {
    let name = asset.name.to_ascii_lowercase();
    if name.contains("updater") || name.contains("uninstall") {
        return -100;
    }
    let base_score = release_asset_score(asset, &PackagePreference::Portable, false);
    if base_score <= 0 {
        return base_score;
    }

    let mut score = base_score;
    if name == "neko-legends-control-center-portable.exe" {
        score += 140;
    }
    if name.contains("control") || name.contains("nekolegends") || name.contains("neko-legends") {
        score += 50;
    }
    if name.contains("portable") {
        score += 50;
    }
    if name.ends_with(".exe") {
        score += 25;
    }
    if is_installer_asset_name(&name) {
        score -= 200;
    }
    score
}

fn best_control_center_asset(release: &GitHubRelease) -> Option<&GitHubReleaseAsset> {
    release
        .assets
        .iter()
        .filter(|asset| !asset.browser_download_url.trim().is_empty())
        .max_by_key(|asset| control_center_asset_score(asset))
        .filter(|asset| control_center_asset_score(asset) > 0)
}

fn github_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!(
            "{}/{}",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION")
        ))
        .build()
        .map_err(|err| err.to_string())
}

fn apply_release_metadata(
    launcher_app: &mut LauncherApp,
    release: &GitHubRelease,
    checked_at: &str,
) {
    launcher_app.latest_version = Some(release.tag_name.clone());
    launcher_app.release_url = Some(release.html_url.clone());
    launcher_app.release_notes = release
        .body
        .as_ref()
        .map(|body| body.chars().take(240).collect());
    launcher_app.release_checked_at = Some(checked_at.to_string());
}

fn release_options(releases: &[GitHubRelease]) -> Vec<ReleaseOption> {
    releases
        .iter()
        .map(|release| ReleaseOption {
            tag_name: release.tag_name.clone(),
            html_url: release.html_url.clone(),
        })
        .collect()
}

fn version_parts(version: &str) -> Vec<u32> {
    version
        .trim()
        .trim_start_matches('v')
        .split(|character: char| !character.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<u32>().unwrap_or(0))
        .collect()
}

fn is_newer_version(latest: &str, current: &str) -> bool {
    let latest_parts = version_parts(latest);
    let current_parts = version_parts(current);
    let max_len = latest_parts.len().max(current_parts.len()).max(1);

    for index in 0..max_len {
        let latest_part = *latest_parts.get(index).unwrap_or(&0);
        let current_part = *current_parts.get(index).unwrap_or(&0);
        if latest_part > current_part {
            return true;
        }
        if latest_part < current_part {
            return false;
        }
    }

    false
}

/// Token for GitHub API calls, if the user has one: `GITHUB_TOKEN`/`GH_TOKEN`, or
/// the GitHub CLI's login (`gh auth token`). Signed-in calls get 5,000 requests
/// an hour instead of 60 per IP address, which a few scans can use up.
fn github_token() -> Option<String> {
    static TOKEN: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    TOKEN
        .get_or_init(|| {
            for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
                if let Ok(value) = std::env::var(key) {
                    if !value.trim().is_empty() {
                        return Some(value.trim().to_string());
                    }
                }
            }
            let mut command = std::process::Command::new("gh");
            command.args(["auth", "token"]);
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x08000000);
            }
            let output = command.output().ok()?;
            let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
            (output.status.success() && !token.is_empty()).then_some(token)
        })
        .clone()
}

/// Last successful release list per repo, used when GitHub refuses API calls
/// (rate limit, offline). Asset downloads themselves are not rate limited.
fn release_cache_path(repo: &str) -> Option<PathBuf> {
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
    }?;
    Some(
        base.join("NekoLegends")
            .join("control-center")
            .join("releases")
            .join(format!("{}.json", safe_file_segment(repo))),
    )
}

fn read_cached_releases(repo: &str) -> Option<Vec<GitHubRelease>> {
    let bytes = fs::read(release_cache_path(repo)?).ok()?;
    serde_json::from_slice::<Vec<GitHubRelease>>(&bytes)
        .ok()
        .filter(|releases| !releases.is_empty())
}

async fn fetch_releases(
    client: &reqwest::Client,
    repo: &str,
) -> Result<Vec<GitHubRelease>, String> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/releases?per_page=20",
        GITHUB_OWNER, repo
    );
    let mut request = client.get(url);
    if let Some(token) = github_token() {
        request = request.bearer_auth(token);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return read_cached_releases(repo).ok_or_else(|| error.to_string());
        }
    };
    let status = response.status();
    if status.as_u16() == 404 {
        return Err("No public releases found yet.".to_string());
    }
    if !status.is_success() {
        let rate_limited = matches!(status.as_u16(), 403 | 429)
            && response
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|value| value.to_str().ok())
                == Some("0");
        if let Some(cached) = read_cached_releases(repo) {
            return Ok(cached);
        }
        if rate_limited {
            let minutes = response
                .headers()
                .get("x-ratelimit-reset")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<i64>().ok())
                .map(|reset| ((reset - Utc::now().timestamp()).max(0) + 59) / 60);
            let wait = minutes
                .map(|minutes| format!("Try again in about {minutes} min"))
                .unwrap_or_else(|| "Try again later".to_string());
            return Err(format!(
                "GitHub's hourly limit for release checks was reached. {wait}, or sign in with the GitHub CLI (`gh auth login`) to raise the limit."
            ));
        }
        return Err(format!("GitHub returned {status}."));
    }

    let bytes = response.bytes().await.map_err(|err| err.to_string())?;
    let releases = serde_json::from_slice::<Vec<GitHubRelease>>(&bytes)
        .map_err(|err| err.to_string())?;
    if releases.is_empty() {
        return Err("No public releases found yet.".to_string());
    }
    if let Some(path) = release_cache_path(repo) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, &bytes);
    }
    Ok(releases)
}

/// The API address of a release asset, if it is safe to send the GitHub login to:
/// only GitHub's own API, and only for this suite's repos.
fn private_asset_url(asset: &GitHubReleaseAsset) -> Option<&str> {
    let prefix = format!("https://api.github.com/repos/{GITHUB_OWNER}/");
    asset.url.starts_with(&prefix).then_some(asset.url.as_str())
}

/// Requests a release asset. The normal download link of a private repo answers 404
/// even when the user has access, so then ask the API with the user's GitHub login.
/// (reqwest drops the login when GitHub redirects to its file storage.)
async fn request_release_asset(
    client: &reqwest::Client,
    asset: &GitHubReleaseAsset,
) -> Result<reqwest::Response, String> {
    let response = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(|err| err.to_string())?;
    if response.status().as_u16() != 404 {
        return Ok(response);
    }
    let (Some(url), Some(token)) = (private_asset_url(asset), github_token()) else {
        return Ok(response);
    };
    client
        .get(url)
        .header("Accept", "application/octet-stream")
        .bearer_auth(token)
        .send()
        .await
        .map_err(|err| err.to_string())
}

async fn fetch_release_batch(
    client: &reqwest::Client,
    batch: Vec<(usize, usize, String)>,
) -> Vec<(usize, usize, Result<Vec<GitHubRelease>, String>)> {
    let mut tasks = tokio::task::JoinSet::new();
    for (position, index, repo) in batch {
        let client = client.clone();
        tasks.spawn(async move {
            let result = fetch_releases(&client, &repo).await;
            (position, index, result)
        });
    }

    let mut results = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok(result) => results.push(result),
            Err(error) => results.push((
                0,
                usize::MAX,
                Err(format!("Release scan task failed: {error}")),
            )),
        }
    }
    results
}

fn emit_release_scan_progress(
    app: &AppHandle,
    current: usize,
    total: usize,
    launcher_app: &LauncherApp,
    status: &str,
) {
    let _ = app.emit(
        "release-scan-progress",
        ReleaseScanProgress {
            current,
            total,
            app_id: launcher_app.id.clone(),
            app_name: launcher_app.name.clone(),
            status: status.to_string(),
        },
    );
}

fn executable_score(path: &Path, app_id: &str, repo: &str, app_name: &str) -> i32 {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let compact: String = name
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect();
    let app_id = app_id.to_ascii_lowercase();
    let repo = repo.to_ascii_lowercase();
    let compact_app_name = normalized_compact_name(app_name);
    let mut score = 10;

    if name.contains(&app_id) || name.contains(&repo) || compact_app_name.is_some_and(|c| compact.contains(&c)) {
        score += 40;
    }
    if name.contains("portable") {
        score += 20;
    }
    if name.contains("setup")
        || name.contains("installer")
        || name.contains("uninstall")
        || name.contains("update")
    {
        score -= 35;
    }
    score
}

/// Compact (alphanumeric-only, lowercase) form of a display name, e.g.
/// "DepthMap AI" -> "depthmapai". Returns `None` when the result is too short
/// to be a meaningful match signal (avoids spurious matches like "AI").
fn normalized_compact_name(value: &str) -> Option<String> {
    let compact: String = value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(|character| character.to_lowercase())
        .collect();
    if compact.len() >= 5 {
        Some(compact)
    } else {
        None
    }
}

fn find_best_executable(
    root: &Path,
    app_id: &str,
    repo: &str,
    app_name: &str,
) -> Result<Option<PathBuf>, String> {
    let mut stack = vec![root.to_path_buf()];
    let mut best: Option<(i32, PathBuf)> = None;

    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|err| err.to_string())? {
            let entry = entry.map_err(|err| err.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if is_native_executable_file(&path) {
                let score = executable_score(&path, app_id, repo, app_name);
                let should_replace = match best.as_ref() {
                    Some((best_score, _)) => score > *best_score,
                    None => true,
                };
                if should_replace {
                    best = Some((score, path));
                }
            }
        }
    }

    Ok(best.map(|(_, path)| path))
}

fn control_center_executable_score(path: &Path) -> i32 {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let compact_name: String = name
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect();
    let mut score = 10;

    if name == "neko-legends-control-center-portable.exe" {
        score += 140;
    }
    if compact_name.contains("nekolegendscontrolcenter") {
        score += 80;
    }
    if name.contains("control") {
        score += 40;
    }
    if name.contains("portable") || name.contains("standalone") {
        score += 35;
    }
    score
}

fn find_control_center_update_executable(root: &Path) -> Result<Option<PathBuf>, String> {
    let mut stack = vec![root.to_path_buf()];
    let mut best: Option<(i32, PathBuf)> = None;

    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|err| err.to_string())? {
            let entry = entry.map_err(|err| err.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if is_launchable_executable_path(&path) {
                let score = control_center_executable_score(&path);
                let should_replace = match best.as_ref() {
                    Some((best_score, _)) => score > *best_score,
                    None => true,
                };
                if should_replace {
                    best = Some((score, path));
                }
            }
        }
    }

    Ok(best.filter(|(score, _)| *score > 20).map(|(_, path)| path))
}

fn is_web_launch_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
        })
}

fn is_launch_path(path: &Path) -> bool {
    is_launchable_executable_path(path) || is_web_launch_path(path)
}

fn web_launch_score(path: &Path, app_id: &str, repo: &str) -> i32 {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let app_id = app_id.to_ascii_lowercase();
    let repo = repo.to_ascii_lowercase();
    let mut score = 10;

    if name == "wallpaper.html" {
        score += 90;
    }
    if name == "index.html" {
        score += 70;
    }
    if name.contains(&app_id) || name.contains(&repo) {
        score += 30;
    }
    if name.contains("readme") || name.contains("license") {
        score -= 100;
    }
    score
}

fn find_lively_launch_path(root: &Path) -> Result<Option<PathBuf>, String> {
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|err| err.to_string())? {
            let entry = entry.map_err(|err| err.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }

            let is_lively_info = path
                .file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("LivelyInfo.json"));
            if !is_lively_info {
                continue;
            }

            let raw = fs::read_to_string(&path).map_err(|err| err.to_string())?;
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Some(file_name) = value
                .get("FileName")
                .and_then(|value| value.as_str())
                .filter(|value| !value.trim().is_empty())
            else {
                continue;
            };
            let Some(parent) = path.parent() else {
                continue;
            };
            let candidate = parent.join(file_name);
            if candidate.exists() && is_launch_path(&candidate) {
                return Ok(Some(candidate));
            }
        }
    }

    Ok(None)
}

fn find_best_web_launch_path(
    root: &Path,
    app_id: &str,
    repo: &str,
) -> Result<Option<PathBuf>, String> {
    let mut stack = vec![root.to_path_buf()];
    let mut best: Option<(i32, PathBuf)> = None;

    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|err| err.to_string())? {
            let entry = entry.map_err(|err| err.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if is_web_launch_path(&path) {
                let score = web_launch_score(&path, app_id, repo);
                let should_replace = match best.as_ref() {
                    Some((best_score, _)) => score > *best_score,
                    None => true,
                };
                if should_replace {
                    best = Some((score, path));
                }
            }
        }
    }

    Ok(best.map(|(_, path)| path))
}

fn find_best_launch_path(
    root: &Path,
    app_id: &str,
    repo: &str,
    app_name: &str,
) -> Result<Option<PathBuf>, String> {
    if let Some(executable_path) = find_best_executable(root, app_id, repo, app_name)? {
        return Ok(Some(executable_path));
    }
    if let Some(lively_path) = find_lively_launch_path(root)? {
        return Ok(Some(lively_path));
    }
    find_best_web_launch_path(root, app_id, repo)
}

fn package_archive_score(path: &Path, app_id: &str, repo: &str) -> i32 {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let app_id = app_id.to_ascii_lowercase();
    let repo = repo.to_ascii_lowercase();
    let mut score = 10;

    if name.contains(&app_id) || name.contains(&repo) {
        score += 50;
    }
    if name.contains("source") || name.contains("src") {
        score -= 40;
    }
    score
}

fn find_best_package_archive(
    root: &Path,
    app_id: &str,
    repo: &str,
) -> Result<Option<PathBuf>, String> {
    let mut stack = vec![root.to_path_buf()];
    let mut best: Option<(i32, PathBuf)> = None;

    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|err| err.to_string())? {
            let entry = entry.map_err(|err| err.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
            {
                let score = package_archive_score(&path, app_id, repo);
                let should_replace = match best.as_ref() {
                    Some((best_score, _)) => score > *best_score,
                    None => true,
                };
                if should_replace {
                    best = Some((score, path));
                }
            }
        }
    }

    Ok(best.map(|(_, path)| path))
}

fn cleanup_redundant_archives_near_launch_path(launch_path: &Path) {
    let Some(folder) = launch_path.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn cleanup_wallpaper_package_dir(target_dir: &Path, package_path: &Path) -> Result<(), String> {
    let package_path = package_path
        .canonicalize()
        .unwrap_or_else(|_| package_path.to_path_buf());
    for entry in fs::read_dir(target_dir).map_err(|err| err.to_string())? {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        let comparable_path = path.canonicalize().unwrap_or_else(|_| path.clone());
        if comparable_path == package_path {
            continue;
        }
        if path.is_dir() {
            fs::remove_dir_all(&path).map_err(|err| err.to_string())?;
        } else {
            fs::remove_file(&path).map_err(|err| err.to_string())?;
        }
    }
    Ok(())
}

fn extract_zip(zip_path: &Path, target_dir: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path).map_err(|err| err.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|err| err.to_string())?;

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|err| err.to_string())?;
        let Some(enclosed_name) = entry.enclosed_name().map(|path| path.to_path_buf()) else {
            continue;
        };
        let output_path = target_dir.join(enclosed_name);

        if entry.is_dir() {
            fs::create_dir_all(&output_path).map_err(|err| err.to_string())?;
            continue;
        }

        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }

        let mut output = fs::File::create(&output_path).map_err(|err| err.to_string())?;
        io::copy(&mut entry, &mut output).map_err(|err| err.to_string())?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&output_path, fs::Permissions::from_mode(mode & 0o777));
        }
    }

    Ok(())
}

fn clamp_window_dimension(value: u32, min: u32, monitor_max: u32) -> u32 {
    let max = monitor_max.max(1);
    value.max(min.min(max)).min(max)
}

fn default_window_size_for_monitor(monitor_width: u32, monitor_height: u32) -> PhysicalSize<u32> {
    if monitor_width < monitor_height {
        let width = ((monitor_width as f32) * PORTRAIT_WINDOW_WIDTH_RATIO).round() as u32;
        let height = ((width as f32)
            * (FALLBACK_WINDOW_HEIGHT as f32 / FALLBACK_WINDOW_WIDTH as f32))
            .round() as u32;
        return PhysicalSize::new(width.max(1), height.max(1));
    }

    PhysicalSize::new(
        monitor_width.saturating_div(4).max(FALLBACK_WINDOW_WIDTH),
        monitor_height.saturating_div(4).max(FALLBACK_WINDOW_HEIGHT),
    )
}

fn preferred_window_size(
    settings: &AppSettings,
    monitor_size: Option<PhysicalSize<u32>>,
) -> PhysicalSize<u32> {
    let monitor_width = monitor_size
        .as_ref()
        .map(|size| size.width)
        .unwrap_or(FALLBACK_WINDOW_WIDTH);
    let monitor_height = monitor_size
        .as_ref()
        .map(|size| size.height)
        .unwrap_or(FALLBACK_WINDOW_HEIGHT);
    let default_size = default_window_size_for_monitor(monitor_width, monitor_height);
    let width = settings.window_width.unwrap_or(default_size.width);
    let height = settings.window_height.unwrap_or(default_size.height);

    PhysicalSize::new(
        clamp_window_dimension(width, MIN_WINDOW_WIDTH, monitor_width),
        clamp_window_dimension(height, MIN_WINDOW_HEIGHT, monitor_height),
    )
}

fn apply_initial_window_size(app: &AppHandle, window: &WebviewWindow) -> Result<(), String> {
    let settings = read_settings(app);
    let monitor_size = window
        .current_monitor()
        .map_err(|err| err.to_string())?
        .or_else(|| window.primary_monitor().ok().flatten())
        .map(|monitor| *monitor.size());
    let size = preferred_window_size(&settings, monitor_size);

    window
        .set_size(Size::Physical(size))
        .map_err(|err| err.to_string())?;
    let _ = window.center();
    Ok(())
}

fn persist_window_size(app: &AppHandle, size: PhysicalSize<u32>) -> Result<(), String> {
    if size.width < MIN_WINDOW_WIDTH || size.height < MIN_WINDOW_HEIGHT {
        return Ok(());
    }
    let mut settings = read_settings(app);
    settings.window_width = Some(size.width);
    settings.window_height = Some(size.height);
    write_json_file(&settings_path(app)?, &settings)
}

fn queue_window_size_persist(app: AppHandle, size: PhysicalSize<u32>) {
    if size.width < MIN_WINDOW_WIDTH || size.height < MIN_WINDOW_HEIGHT {
        return;
    }

    let save_state =
        WINDOW_SIZE_SAVE_STATE.get_or_init(|| Mutex::new(WindowSizeSaveState::default()));
    let start_worker = match save_state.lock() {
        Ok(mut state) => {
            state.pending = Some(size);
            if state.worker_active {
                false
            } else {
                state.worker_active = true;
                true
            }
        }
        Err(error) => {
            eprintln!("Failed to queue window size save: {error}");
            false
        }
    };

    if !start_worker {
        return;
    }

    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(WINDOW_SIZE_SAVE_DEBOUNCE_MS));
        let next_size = match save_state.lock() {
            Ok(mut state) => match state.pending.take() {
                Some(size) => Some(size),
                None => {
                    state.worker_active = false;
                    None
                }
            },
            Err(error) => {
                eprintln!("Failed to read queued window size: {error}");
                return;
            }
        };

        let Some(next_size) = next_size else {
            break;
        };

        if let Err(error) = persist_window_size(&app, next_size) {
            eprintln!("Failed to save window size: {error}");
        }
    });
}

#[tauri::command]
fn get_state(app: AppHandle) -> Result<ControlCenterState, String> {
    let data_dir = app_data_dir(&app)?.to_string_lossy().to_string();
    let apps = read_apps(&app);
    save_apps(&app, &apps)?;

    Ok(ControlCenterState {
        settings: read_settings(&app),
        apps,
        build_version: app.package_info().version.to_string(),
        data_dir,
    })
}

#[tauri::command]
async fn refresh_tools_catalog(app: AppHandle) -> Result<Vec<LauncherApp>, String> {
    if !read_settings(&app).use_remote_catalog {
        let apps = read_apps(&app);
        save_apps(&app, &apps)?;
        return Ok(apps);
    }

    let client = github_client()?;
    let response = client
        .get(TOOLS_CATALOG_URL)
        .send()
        .await
        .map_err(|err| err.to_string())?;
    if !response.status().is_success() {
        return Err(format!("Tools catalog returned {}.", response.status()));
    }

    let bytes = response.bytes().await.map_err(|err| err.to_string())?;
    let catalog = serde_json::from_slice::<ToolsCatalog>(&bytes).map_err(|err| err.to_string())?;
    let mut catalog = clean_tools_catalog(catalog)?;
    if catalog.updated_at.is_none() {
        catalog.updated_at = Some(Utc::now().to_rfc3339());
    }
    write_json_file(&tools_catalog_path(&app)?, &catalog)?;
    let apps = read_apps(&app);
    save_apps(&app, &apps)?;
    Ok(apps)
}

#[tauri::command]
fn save_settings(app: AppHandle, request: SaveSettingsRequest) -> Result<AppSettings, String> {
    let mut settings = read_settings(&app);
    if let Some(theme) = request.theme {
        settings.theme = theme;
    }
    if let Some(compact_labels) = request.compact_labels {
        settings.compact_labels = compact_labels;
    }
    if let Some(use_remote_catalog) = request.use_remote_catalog {
        settings.use_remote_catalog = use_remote_catalog;
    }
    if let Some(agent_control_auto_start) = request.agent_control_auto_start {
        settings.agent_control_auto_start = agent_control_auto_start;
    }
    if let Some(categories) = request.categories {
        settings.categories = normalize_categories(categories);
    }
    write_json_file(&settings_path(&app)?, &settings)?;
    let apps = read_apps(&app);
    write_capability_provider_catalog_best_effort(&app, &apps);
    Ok(settings)
}

#[tauri::command]
fn save_executable(
    app: AppHandle,
    request: SaveExecutableRequest,
) -> Result<Vec<LauncherApp>, String> {
    let mut apps = read_apps(&app);
    let target = apps
        .iter_mut()
        .find(|candidate| candidate.id == request.app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    let path = PathBuf::from(request.executable_path.trim());
    if !path.exists() {
        return Err("Launch path does not exist".to_string());
    }
    if !is_launch_path(&path) {
        return Err(if cfg!(windows) {
            "Choose an .exe, .html, or .htm launch file."
        } else {
            "Choose an .AppImage, executable, .html, or .htm launch file."
        }.to_string());
    }
    let version = manual_version_label(target, &path);
    add_installed_version(target, version.clone(), Some(&path), None);
    target.executable_path = Some(path.to_string_lossy().to_string());
    target.installed_version = Some(version.clone());
    target.selected_version = Some(version);
    if target.installed_versions.len() > MAX_INSTALLED_APP_VERSIONS {
        target
            .installed_versions
            .truncate(MAX_INSTALLED_APP_VERSIONS);
    }
    save_apps(&app, &apps)?;
    Ok(apps)
}

#[tauri::command]
fn get_default_install_dir() -> Result<String, String> {
    default_install_dir().map(|path| path.to_string_lossy().to_string())
}

#[tauri::command]
fn save_layout(app: AppHandle, request: SaveLayoutRequest) -> Result<ControlCenterState, String> {
    let mut next_apps = merge_catalog_apps(request.apps, read_effective_tools_catalog(&app).tools);
    let mut settings = read_settings(&app);
    if next_apps.iter().all(|candidate| !candidate.visible) {
        for candidate in next_apps.iter_mut() {
            candidate.visible = true;
        }
    }
    if let Some(categories) = request.categories {
        settings.categories = normalize_categories(categories);
        write_json_file(&settings_path(&app)?, &settings)?;
    }
    save_apps(&app, &next_apps)?;
    get_state(app)
}

#[tauri::command]
fn reset_layout(app: AppHandle) -> Result<ControlCenterState, String> {
    let current_apps = read_apps(&app);
    let mut settings = read_settings(&app);
    let mut reset_apps = Vec::new();

    for mut default_app in read_effective_tools_catalog(&app).tools {
        if let Some(existing) = current_apps
            .iter()
            .find(|candidate| candidate.id == default_app.id)
        {
            default_app.executable_path = existing.executable_path.clone();
            default_app.installed_version = existing.installed_version.clone();
            default_app.selected_version = existing.selected_version.clone();
            default_app.installed_versions = existing.installed_versions.clone();
            default_app.latest_version = existing.latest_version.clone();
            default_app.release_url = existing.release_url.clone();
            default_app.release_checked_at = existing.release_checked_at.clone();
            default_app.release_notes = existing.release_notes.clone();
            default_app.release_options = existing.release_options.clone();
            default_app.package_preference = existing.package_preference.clone();
            default_app.package_path = existing.package_path.clone();
        }
        default_app.visible = true;
        reset_apps.push(default_app);
    }

    save_apps(&app, &reset_apps)?;
    settings.categories = default_categories();
    write_json_file(&settings_path(&app)?, &settings)?;
    get_state(app)
}

fn running_apps() -> &'static Mutex<BTreeMap<String, RunningApp>> {
    RUNNING_APPS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Periodically reaps launched apps that have exited, so they do not linger as
/// zombies and a later Launch does not mistake them for a running copy.
fn start_running_app_reaper() {
    RUNNING_APP_REAPER.get_or_init(|| {
        thread::spawn(|| loop {
            thread::sleep(RUNNING_APP_REAP_INTERVAL);
            if let Ok(mut running) = running_apps().lock() {
                running.retain(|_, app| matches!(app.child.try_wait(), Ok(None)));
            }
        });
    });
}

/// Stops a running app before it is relaunched.
///
/// On Linux an AppImage serves its own files from a FUSE mount that goes away
/// as soon as the main process exits, and a multi-process app (Electron,
/// Chromium) keeps helper processes running from that mount. Killing only the
/// main process left those helpers to die with SIGBUS. So ask the main
/// process to quit (SIGTERM), which lets the app shut its own helpers down,
/// and only if it does not exit in time force-kill its whole process group.
#[cfg(unix)]
fn stop_running_app(child: &mut Child) {
    let pid = child.id() as libc::pid_t;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + RELAUNCH_GRACEFUL_TIMEOUT;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            _ => return,
        }
    }
    // Still running, so it has not been reaped and its process group id is
    // still ours to signal.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(unix))]
fn stop_running_app(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn launch_or_relaunch_executable(app_id: &str, path: &Path) -> Result<bool, String> {
    start_running_app_reaper();
    let mut running = running_apps()
        .lock()
        .map_err(|_| "Could not access running app state.".to_string())?;
    let mut relaunched = false;

    if let Some(existing) = running.get_mut(app_id) {
        if matches!(existing.child.try_wait(), Ok(None)) {
            if existing.launched_at.elapsed() < RELAUNCH_DEBOUNCE {
                return Ok(false);
            }
            relaunched = true;
            stop_running_app(&mut existing.child);
        }
        running.remove(app_id);
    }

    let mut command = native_app_command(path);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so a hung app can be force-killed with all
        // of its helper processes.
        command.process_group(0);
    }
    let child = command.spawn().map_err(|err| err.to_string())?;
    running.insert(
        app_id.to_string(),
        RunningApp {
            child,
            launched_at: Instant::now(),
        },
    );
    Ok(relaunched)
}

#[tauri::command]
fn launch_app(app: AppHandle, request: LaunchRequest) -> Result<LaunchResult, String> {
    let mut apps = read_apps(&app);
    let index = apps
        .iter()
        .position(|candidate| candidate.id == request.app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    if let Some(version) = request
        .version
        .as_deref()
        .filter(|version| !version.trim().is_empty())
    {
        select_installed_version(&mut apps[index], version)?;
    }
    let launcher_app = &apps[index];
    let Some(executable_path) = launcher_app.executable_path.as_deref() else {
        return Err("No launch file has been configured for this app".to_string());
    };
    let path = PathBuf::from(executable_path);
    if !path.exists() {
        return Err("Configured launch file no longer exists".to_string());
    }
    let relaunched = if is_launchable_executable_path(&path) {
        launch_or_relaunch_executable(&request.app_id, &path)?
    } else if is_web_launch_path(&path) {
        open_external(&path)?;
        false
    } else {
        return Err("Configured launch file is not supported".to_string());
    };
    save_apps(&app, &apps)?;
    Ok(LaunchResult { apps, relaunched })
}

#[tauri::command]
fn select_app_version(app: AppHandle, request: LaunchRequest) -> Result<Vec<LauncherApp>, String> {
    let version = request
        .version
        .as_deref()
        .filter(|version| !version.trim().is_empty())
        .ok_or_else(|| "Choose an installed version first.".to_string())?;
    let mut apps = read_apps(&app);
    let index = apps
        .iter()
        .position(|candidate| candidate.id == request.app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    select_installed_version(&mut apps[index], version)?;
    save_apps(&app, &apps)?;
    Ok(apps)
}

fn headless_agent_args(app_id: &str, port: u16) -> Result<Vec<String>, String> {
    match app_id {
        "sprite-atlas-packer" => Ok(vec![
            "--headless".to_string(),
            "--serve".to_string(),
            "--port".to_string(),
            port.to_string(),
        ]),
        "image-to-splat" => Ok(vec![
            "--serve-agent-api".to_string(),
            "--agent-api-port".to_string(),
            port.to_string(),
        ]),
        "asset-vault"
        | "batchlapse"
        | "seamless-image-edit"
        | "cutscene-converter"
        | "depth-map-ai-generator"
        | "image-to-3d"
        | "multi-angle-edit" => Ok(vec![
            "--headless".to_string(),
            "--agent-api-port".to_string(),
            port.to_string(),
        ]),
        _ => Err(
            "This app does not advertise a Control Center headless launch mode yet.".to_string(),
        ),
    }
}

#[tauri::command]
fn launch_agent_api_headless(app: AppHandle, request: LaunchRequest) -> Result<(), String> {
    let apps = read_apps(&app);
    let launcher_app = apps
        .iter()
        .find(|candidate| candidate.id == request.app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    let Some(executable_path) = launcher_app.executable_path.as_deref() else {
        return Err("No launch file has been configured for this app".to_string());
    };
    let path = PathBuf::from(executable_path);
    if !path.exists() {
        return Err("Configured launch file no longer exists".to_string());
    }
    if !is_launchable_executable_path(&path) {
        return Err("Headless Agent API launch requires a Windows executable.".to_string());
    }

    let registry = read_agent_api_registry()?;
    let entries = merged_agent_api_entries(&registry);
    let entry = entries
        .iter()
        .find(|entry| entry.app_id == request.app_id)
        .ok_or_else(|| "This app is not in the Agent API registry.".to_string())?;
    let args = headless_agent_args(&request.app_id, entry.port)?;
    native_app_command(&path)
        .args(args)
        .spawn()
        .map(|_| ())
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn open_release_url(app: AppHandle, request: LaunchRequest) -> Result<(), String> {
    let apps = read_apps(&app);
    let launcher_app = apps
        .iter()
        .find(|candidate| candidate.id == request.app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    let url = launcher_app
        .release_url
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "https://github.com/{}/{}/releases",
                GITHUB_OWNER, launcher_app.repo
            )
        });
    open_external(&url)
}

#[tauri::command]
fn open_repository_url(app: AppHandle, request: LaunchRequest) -> Result<(), String> {
    let apps = read_apps(&app);
    let launcher_app = apps
        .iter()
        .find(|candidate| candidate.id == request.app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    let url = format!("https://github.com/{}/{}", GITHUB_OWNER, launcher_app.repo);
    open_external(&url)
}

#[tauri::command]
fn open_demo_url(app: AppHandle, request: LaunchRequest) -> Result<(), String> {
    let apps = read_apps(&app);
    let launcher_app = apps
        .iter()
        .find(|candidate| candidate.id == request.app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    let url = launcher_app
        .demo_url
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "This app does not have a hosted demo.".to_string())?;
    open_external(&url)
}

#[tauri::command]
async fn check_control_center_update(app: AppHandle) -> Result<ControlCenterUpdate, String> {
    let client = github_client()?;
    let current_version = app.package_info().version.to_string();
    let checked_at = Utc::now().to_rfc3339();

    match fetch_releases(&client, CONTROL_CENTER_REPO).await {
        Ok(releases) => {
            let latest = releases.first();
            let latest_version = latest.map(|release| release.tag_name.clone());
            let release_url = latest.map(|release| release.html_url.clone());
            let release_notes = latest.and_then(|release| {
                release
                    .body
                    .as_ref()
                    .map(|body| body.chars().take(240).collect())
            });
            let update_available = latest_version
                .as_deref()
                .is_some_and(|latest| is_newer_version(latest, &current_version));

            Ok(ControlCenterUpdate {
                current_version,
                latest_version,
                release_url,
                release_notes,
                checked_at,
                update_available,
            })
        }
        Err(error) => Err(error),
    }
}

#[tauri::command]
fn open_control_center_release(update: ControlCenterUpdate) -> Result<(), String> {
    let url = update
        .release_url
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "https://github.com/{}/{}/releases",
                GITHUB_OWNER, CONTROL_CENTER_REPO
            )
        });
    open_external(&url)
}

fn ensure_update_target_writable(target_exe: &Path) -> Result<PathBuf, String> {
    let target_dir = target_exe
        .parent()
        .ok_or_else(|| "Could not locate the Control Center folder.".to_string())?
        .to_path_buf();
    let probe_path = target_dir.join(format!(".nlcc-update-check-{}", std::process::id()));
    fs::write(&probe_path, b"ok").map_err(|_| {
        "This Control Center folder is protected. Download the latest portable build from the release page instead.".to_string()
    })?;
    let _ = fs::remove_file(probe_path);
    Ok(target_dir)
}

fn self_update_script() -> &'static str {
    r#"
param(
    [int]$ParentPid,
    [string]$SourceExe,
    [string]$TargetExe,
    [string]$RelaunchDir,
    [string]$LogPath
)

$ErrorActionPreference = 'Stop'

function Write-UpdateLog {
    param([string]$Message)
    try {
        $folder = Split-Path -Parent $LogPath
        if ($folder -and -not (Test-Path -LiteralPath $folder)) {
            New-Item -ItemType Directory -Path $folder -Force | Out-Null
        }
        Add-Content -LiteralPath $LogPath -Value ("{0} {1}" -f (Get-Date).ToString("s"), $Message)
    } catch {
    }
}

try {
    Write-UpdateLog "Waiting for Control Center to close."
    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline) {
        $running = Get-Process -Id $ParentPid -ErrorAction SilentlyContinue
        if ($null -eq $running) {
            break
        }
        Start-Sleep -Milliseconds 250
    }

    if (-not (Test-Path -LiteralPath $SourceExe)) {
        throw "Downloaded update file is missing."
    }
    if (-not (Test-Path -LiteralPath $RelaunchDir)) {
        New-Item -ItemType Directory -Path $RelaunchDir -Force | Out-Null
    }

    $backup = Join-Path $RelaunchDir ((Split-Path -Leaf $TargetExe) + ".previous")
    Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue

    $copied = $false
    for ($attempt = 0; $attempt -lt 120; $attempt++) {
        try {
            if (Test-Path -LiteralPath $TargetExe) {
                Copy-Item -LiteralPath $TargetExe -Destination $backup -Force -ErrorAction SilentlyContinue
            }
            Copy-Item -LiteralPath $SourceExe -Destination $TargetExe -Force
            $copied = $true
            break
        } catch {
            Start-Sleep -Milliseconds 500
        }
    }

    if (-not $copied) {
        if ((-not (Test-Path -LiteralPath $TargetExe)) -and (Test-Path -LiteralPath $backup)) {
            Move-Item -LiteralPath $backup -Destination $TargetExe -Force
        }
        if (Test-Path -LiteralPath $TargetExe) {
            Start-Process -FilePath $TargetExe -WorkingDirectory $RelaunchDir
        }
        throw "Could not replace the Control Center executable."
    }

    Write-UpdateLog "Launching updated Control Center."
    Start-Process -FilePath $TargetExe -WorkingDirectory $RelaunchDir
} catch {
    Write-UpdateLog ("Update failed: " + $_.Exception.Message)
    if (Test-Path -LiteralPath $TargetExe) {
        Start-Process -FilePath $TargetExe -WorkingDirectory $RelaunchDir
    }
}
"#
}

/// Path of the AppImage file this process was started from (set by the
/// AppImage runtime), if any.
fn running_appimage_path() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
}

/// Linux: swap the running AppImage for the downloaded one and relaunch. The
/// running process keeps its mounted/extracted copy, so replacing the file by
/// rename is safe.
fn replace_running_appimage(app: &AppHandle, source: &Path) -> Result<(), String> {
    let target = running_appimage_path()
        .ok_or_else(|| "The Control Center is not running from an AppImage.".to_string())?;
    let staged = target.with_extension("AppImage.new");
    fs::copy(source, &staged).map_err(|err| {
        format!("Could not write the update next to {}: {err}", target.display())
    })?;
    mark_executable(&staged)?;
    fs::rename(&staged, &target).map_err(|err| err.to_string())?;
    native_app_command(&target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| err.to_string())?;
    app.exit(0);
    Ok(())
}

/// Linux, installed from source (scripts/install-omarchy.sh puts a plain
/// binary in ~/.local/bin): keep the downloaded AppImage in the app data
/// folder and turn the installed binary into a small launcher for it. The
/// app launcher entry keeps working unchanged, and from then on the Control
/// Center runs from the AppImage and updates itself like any AppImage install.
fn switch_source_install_to_appimage(app: &AppHandle, source: &Path) -> Result<(), String> {
    let installed = std::env::current_exe().map_err(|err| err.to_string())?;
    let appimage_dir = app_data_dir(app)?.join("control-center");
    fs::create_dir_all(&appimage_dir).map_err(|err| err.to_string())?;
    let appimage = appimage_dir.join("Neko-Legends-Control-Center.AppImage");
    let staged = appimage.with_extension("AppImage.new");
    fs::copy(source, &staged).map_err(|err| {
        format!("Could not save the update to {}: {err}", appimage_dir.display())
    })?;
    mark_executable(&staged)?;
    fs::rename(&staged, &appimage).map_err(|err| err.to_string())?;

    // Replace the installed binary by rename: the running process keeps its own copy.
    let launcher = source_install_launcher_script(&appimage);
    let staged_launcher = installed.with_extension("new");
    fs::write(&staged_launcher, launcher).map_err(|err| {
        format!(
            "Could not update {} (is its folder writable?): {err}",
            installed.display()
        )
    })?;
    mark_executable(&staged_launcher)?;
    fs::rename(&staged_launcher, &installed).map_err(|err| err.to_string())?;

    native_app_command(&appimage)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| err.to_string())?;
    app.exit(0);
    Ok(())
}

/// Shell launcher that starts the Control Center AppImage. AppImages need
/// FUSE 2 to mount themselves; without it (Arch/Omarchy) they extract and run.
fn source_install_launcher_script(appimage: &Path) -> String {
    let quoted = appimage.to_string_lossy().replace('\'', r"'\''");
    format!(
        "#!/bin/sh\n# Neko Legends Control Center: starts the self-updating AppImage (written by the in-app update).\n[ -e /usr/lib/libfuse.so.2 ] || export APPIMAGE_EXTRACT_AND_RUN=1\nexec '{quoted}' \"$@\"\n"
    )
}

/// When started from an AppImage, add (or refresh) an app launcher entry so it
/// shows up in desktop launchers such as Omarchy's. An entry written by
/// scripts/install-omarchy.sh (Exec is not an AppImage) is left alone.
#[cfg(target_os = "linux")]
fn ensure_linux_desktop_entry() {
    let Some(appimage) = running_appimage_path() else {
        return;
    };
    let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
    else {
        return;
    };
    let desktop_path = data_home
        .join("applications")
        .join("neko-legends-control-center.desktop");
    let exec_line = format!("Exec=\"{}\"", appimage.display());
    if let Ok(existing) = fs::read_to_string(&desktop_path) {
        let exec_is_appimage = existing
            .lines()
            .any(|line| line.starts_with("Exec=") && line.to_ascii_lowercase().contains(".appimage"));
        if !exec_is_appimage || existing.lines().any(|line| line == exec_line) {
            return;
        }
    }
    let icon_path = data_home
        .join("icons/hicolor/256x256/apps")
        .join("neko-legends-control-center.png");
    if let Some(parent) = icon_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&icon_path, include_bytes!("../icons/256x256.png"));
    if let Some(parent) = desktop_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Neko Legends Control Center\nComment=Launcher and update hub for Neko Legends apps\n{exec_line}\nIcon=neko-legends-control-center\nTerminal=false\nCategories=Utility;Development;\n"
    );
    let _ = fs::write(&desktop_path, entry);
}

fn schedule_control_center_update(app: &AppHandle, source_exe: &Path) -> Result<(), String> {
    if !cfg!(windows) {
        if !source_exe.exists() {
            return Err("Downloaded Control Center update file is missing.".to_string());
        }
        if running_appimage_path().is_some() {
            return replace_running_appimage(app, source_exe);
        }
        return switch_source_install_to_appimage(app, source_exe);
    }

    if !source_exe.exists() {
        return Err("Downloaded Control Center update file is missing.".to_string());
    }

    let target_exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let target_dir = ensure_update_target_writable(&target_exe)?;
    let updater_dir = app_data_dir(app)?.join("self-updater");
    fs::create_dir_all(&updater_dir).map_err(|err| err.to_string())?;
    let script_path = updater_dir.join("apply-control-center-update.ps1");
    let log_path = updater_dir.join("self-update.log");
    fs::write(&script_path, self_update_script()).map_err(|err| err.to_string())?;

    Command::new("powershell")
        .arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-WindowStyle")
        .arg("Hidden")
        .arg("-File")
        .arg(&script_path)
        .arg("-ParentPid")
        .arg(std::process::id().to_string())
        .arg("-SourceExe")
        .arg(source_exe)
        .arg("-TargetExe")
        .arg(&target_exe)
        .arg("-RelaunchDir")
        .arg(&target_dir)
        .arg("-LogPath")
        .arg(&log_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| err.to_string())?;

    app.exit(0);
    Ok(())
}

#[tauri::command]
async fn install_control_center_update(app: AppHandle) -> Result<(), String> {
    if !cfg!(windows) && running_appimage_path().is_none() && cfg!(debug_assertions) {
        return Err("Automatic updates are off in a development build.".to_string());
    }

    let client = github_client()?;
    let current_version = app.package_info().version.to_string();
    let releases = fetch_releases(&client, CONTROL_CENTER_REPO).await?;
    let release = releases
        .first()
        .ok_or_else(|| "No public Control Center releases found yet.".to_string())?;
    if !is_newer_version(&release.tag_name, &current_version) {
        return Err("Control Center is already up to date.".to_string());
    }
    let asset = best_control_center_asset(release).ok_or_else(|| {
        format!(
            "The latest Control Center release does not have a portable {} download yet.",
            platform_label()
        )
    })?;
    let staging_dir = app_data_dir(&app)?
        .join("self-updates")
        .join(safe_file_segment(&release.tag_name));
    if staging_dir.exists() {
        fs::remove_dir_all(&staging_dir).map_err(|err| err.to_string())?;
    }
    fs::create_dir_all(&staging_dir).map_err(|err| err.to_string())?;

    let asset_path = staging_dir.join(safe_file_segment(&asset.name));
    let response = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(|err| err.to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "Control Center update download failed with {}.",
            response.status()
        ));
    }
    let bytes = response.bytes().await.map_err(|err| err.to_string())?;
    fs::write(&asset_path, &bytes).map_err(|err| err.to_string())?;

    let is_zip_asset = asset_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    let source_exe = if is_launchable_executable_path(&asset_path) {
        asset_path
    } else if is_zip_asset {
        extract_zip(&asset_path, &staging_dir)?;
        find_control_center_update_executable(&staging_dir)?.ok_or_else(|| {
            format!(
                "The Control Center update package did not include a launchable {} app.",
                platform_label()
            )
        })?
    } else {
        return Err(format!(
            "The latest Control Center download is not a portable {} app.",
            platform_label()
        ));
    };

    schedule_control_center_update(&app, &source_exe)
}

#[tauri::command]
fn open_install_folder(app: AppHandle, request: LaunchRequest) -> Result<(), String> {
    let apps = read_apps(&app);
    let launcher_app = apps
        .iter()
        .find(|candidate| candidate.id == request.app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    let folder = launcher_app
        .executable_path
        .as_deref()
        .or(launcher_app.package_path.as_deref())
        .map(PathBuf::from)
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or(default_install_dir()?.join(&launcher_app.id));

    fs::create_dir_all(&folder).map_err(|err| err.to_string())?;
    open_external(&folder)
}

fn agent_control_root(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app_data_dir(app)?.join("agent-control"))
}

fn agent_control_layout(
    app: &AppHandle,
) -> Result<(AgentControlInfo, PathBuf, PathBuf, PathBuf, PathBuf), String> {
    let root = agent_control_root(app)?;
    let inbox = root.join("inbox");
    let outbox = root.join("outbox");
    let history = root.join("history");
    let state_path = root.join("state.json");
    fs::create_dir_all(&inbox).map_err(|err| err.to_string())?;
    fs::create_dir_all(&outbox).map_err(|err| err.to_string())?;
    fs::create_dir_all(&history).map_err(|err| err.to_string())?;
    let info = AgentControlInfo {
        root_dir: root.to_string_lossy().to_string(),
        inbox_dir: inbox.to_string_lossy().to_string(),
        outbox_dir: outbox.to_string_lossy().to_string(),
        history_dir: history.to_string_lossy().to_string(),
        state_path: state_path.to_string_lossy().to_string(),
    };
    Ok((info, inbox, outbox, history, state_path))
}

fn write_agent_control_state(path: &Path, apps: &[LauncherApp]) -> Result<(), String> {
    let value = serde_json::json!({
        "updatedAt": Utc::now().to_rfc3339(),
        "apps": apps,
    });
    write_json_file(path, &value)
}

fn agent_response_file_name(command_path: &Path) -> String {
    let stem = command_path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("command");
    format!("{stem}.result.json")
}

fn agent_history_file_name(command_path: &Path) -> String {
    let stem = command_path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("command");
    format!("{}-{stem}.json", Utc::now().format("%Y%m%dT%H%M%S%.3fZ"))
}

fn require_agent_app_id(command: &AgentControlCommand) -> Result<String, String> {
    command
        .app_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Command requires appId.".to_string())
}

async fn execute_agent_control_command(
    app: AppHandle,
    command: &AgentControlCommand,
) -> Result<serde_json::Value, String> {
    match command.action.clone() {
        AgentControlAction::Status => {
            let apps = read_apps(&app);
            Ok(serde_json::json!({ "apps": apps }))
        }
        AgentControlAction::Scan => {
            let apps = scan_releases(app).await?;
            Ok(serde_json::json!({ "apps": apps }))
        }
        AgentControlAction::Download | AgentControlAction::Update => {
            let app_id = require_agent_app_id(command)?;
            let result = download_release(
                app,
                DownloadRequest {
                    app_id,
                    version: command.version.clone(),
                    package_preference: command.package_preference.clone(),
                },
            )
            .await?;
            serde_json::to_value(result).map_err(|err| err.to_string())
        }
        AgentControlAction::Launch => {
            let app_id = require_agent_app_id(command)?;
            launch_app(
                app,
                LaunchRequest {
                    app_id,
                    version: command.version.clone(),
                },
            )?;
            Ok(serde_json::json!({ "launched": true }))
        }
        AgentControlAction::OpenFolder => {
            let app_id = require_agent_app_id(command)?;
            open_install_folder(
                app,
                LaunchRequest {
                    app_id,
                    version: command.version.clone(),
                },
            )?;
            Ok(serde_json::json!({ "opened": true }))
        }
    }
}

#[tauri::command]
fn get_agent_control_info(app: AppHandle) -> Result<AgentControlInfo, String> {
    let (info, _, _, _, state_path) = agent_control_layout(&app)?;
    let apps = read_apps(&app);
    write_agent_control_state(&state_path, &apps)?;
    Ok(info)
}

#[tauri::command]
fn get_capability_provider_catalog(app: AppHandle) -> Result<CapabilityProviderCatalog, String> {
    let apps = read_apps(&app);
    write_capability_provider_catalog(&app, &apps)
}

#[tauri::command]
fn get_agent_api_dashboard(app: AppHandle) -> Result<AgentApiDashboard, String> {
    let registry = read_agent_api_registry()?;
    let dashboard = agent_api_dashboard_from(registry)?;
    let apps = read_apps(&app);
    write_capability_provider_catalog_best_effort(&app, &apps);
    Ok(dashboard)
}

#[tauri::command]
fn save_agent_api_port(
    app: AppHandle,
    request: SaveAgentApiPortRequest,
) -> Result<AgentApiDashboard, String> {
    if request.port == 0 {
        return Err("Agent API port must be between 1 and 65535.".to_string());
    }

    let registry = read_agent_api_registry()?;
    let mut entries = merged_agent_api_entries(&registry);
    let entry = entries
        .iter_mut()
        .find(|entry| entry.app_id == request.app_id)
        .ok_or_else(|| "Agent API app was not found.".to_string())?;
    entry.port = request.port;
    entry.url = agent_api_url(&entry.bind_address, entry.port);
    entry.openapi_url = format!("{}/openapi.json", entry.url);
    entry.last_seen = Some(Utc::now().to_rfc3339());

    let registry = write_agent_api_registry(entries)?;
    let apps = read_apps(&app);
    write_capability_provider_catalog_best_effort(&app, &apps);
    agent_api_dashboard_from(registry)
}

#[tauri::command]
async fn process_agent_control_commands(app: AppHandle) -> Result<AgentControlPollResult, String> {
    let (info, inbox, outbox, history, state_path) = agent_control_layout(&app)?;
    let mut command_paths = Vec::new();

    for entry in fs::read_dir(&inbox).map_err(|err| err.to_string())? {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        if path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        {
            command_paths.push(path);
        }
    }

    command_paths.sort();
    let mut processed_count = 0usize;

    for command_path in command_paths {
        let raw = fs::read_to_string(&command_path).map_err(|err| err.to_string())?;
        let parsed = serde_json::from_str::<AgentControlCommand>(&raw);
        let processed_at = Utc::now().to_rfc3339();
        let response = match parsed {
            Ok(command) => {
                let result = execute_agent_control_command(app.clone(), &command).await;
                match result {
                    Ok(data) => AgentControlResponse {
                        id: command.id,
                        action: Some(command.action),
                        app_id: command.app_id,
                        ok: true,
                        message: "OK".to_string(),
                        processed_at,
                        data,
                    },
                    Err(error) => AgentControlResponse {
                        id: command.id,
                        action: Some(command.action),
                        app_id: command.app_id,
                        ok: false,
                        message: error,
                        processed_at,
                        data: serde_json::Value::Null,
                    },
                }
            }
            Err(error) => AgentControlResponse {
                id: None,
                action: None,
                app_id: None,
                ok: false,
                message: format!("Invalid command JSON: {error}"),
                processed_at,
                data: serde_json::Value::Null,
            },
        };

        let response_path = outbox.join(agent_response_file_name(&command_path));
        write_json_file(&response_path, &response)?;
        let history_path = history.join(agent_history_file_name(&command_path));
        let _ = fs::rename(&command_path, &history_path).or_else(|_| {
            fs::copy(&command_path, &history_path)?;
            fs::remove_file(&command_path)
        });
        processed_count += 1;
    }

    let apps = read_apps(&app);
    write_agent_control_state(&state_path, &apps)?;
    Ok(AgentControlPollResult {
        processed_count,
        apps,
        info,
    })
}

#[tauri::command]
async fn scan_releases(app: AppHandle) -> Result<Vec<LauncherApp>, String> {
    let _ = refresh_tools_catalog(app.clone()).await;
    let client = github_client()?;
    let mut apps = read_apps(&app);
    let checked_at = Utc::now().to_rfc3339();
    let mut release_jobs = Vec::new();

    for (index, launcher_app) in apps.iter().enumerate() {
        release_jobs.push((index + 1, index, launcher_app.repo.clone()));
    }

    // Check apps with no history first, then the least recently checked apps.
    // The original catalog position is retained only as a stable tie-breaker.
    release_jobs.sort_by_key(|(_, index, _)| {
        let checked_at = apps[*index].release_checked_at.as_deref().unwrap_or_default();
        (apps[*index].release_checked_at.is_some(), checked_at.to_string(), *index)
    });
    for (position, job) in release_jobs.iter_mut().enumerate() {
        job.0 = position + 1;
    }

    let total = release_jobs.len();
    for (batch_index, batch) in release_jobs.chunks(RELEASE_SCAN_BATCH_SIZE).enumerate() {
        if batch_index > 0 {
            let spread = (batch_index as u64 % 3) * RELEASE_SCAN_BATCH_SPREAD_MS;
            tokio::time::sleep(Duration::from_millis(RELEASE_SCAN_BATCH_DELAY_MS + spread)).await;
        }

        for (position, index, _) in batch {
            if let Some(launcher_app) = apps.get(*index) {
                emit_release_scan_progress(&app, *position, total, launcher_app, "checking");
            }
        }
        let results = fetch_release_batch(&client, batch.to_vec()).await;
        for (position, index, result) in results {
            let Some(launcher_app) = apps.get_mut(index) else {
                continue;
            };
            apply_release_scan_result(launcher_app, result, &checked_at);
            emit_release_scan_progress(&app, position, total, launcher_app, "checked");
        }
    }

    save_apps(&app, &apps)?;
    Ok(apps)
}

fn apply_release_scan_result(
    launcher_app: &mut LauncherApp,
    result: Result<Vec<GitHubRelease>, String>,
    checked_at: &str,
) {
    match result {
        Ok(releases) => {
            if let Some(release) = releases.first() {
                apply_release_metadata(launcher_app, release, checked_at);
            }
            launcher_app.release_options = release_options(&releases);
            promote_released_app(launcher_app);
        }
        Err(error) if error == "No public releases found yet." => {
            apply_no_public_release(launcher_app, checked_at);
        }
        Err(error) => {
            launcher_app.release_notes = Some(error);
            launcher_app.release_checked_at = Some(checked_at.to_string());
        }
    }
}

/// Check GitHub releases for one app only (the per-app "Scan" button) — the
/// full scan walks every app in staggered batches and gets slow as the
/// catalog grows.
#[tauri::command]
async fn scan_app_release(app: AppHandle, app_id: String) -> Result<Vec<LauncherApp>, String> {
    let client = github_client()?;
    let repo = read_apps(&app)
        .into_iter()
        .find(|candidate| candidate.id == app_id)
        .map(|candidate| candidate.repo)
        .ok_or_else(|| "App was not found".to_string())?;
    let result = fetch_releases(&client, &repo).await;

    // Re-read after the network wait so changes made meanwhile are kept.
    let mut apps = read_apps(&app);
    let launcher_app = apps
        .iter_mut()
        .find(|candidate| candidate.id == app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    apply_release_scan_result(launcher_app, result, &Utc::now().to_rfc3339());
    save_apps(&app, &apps)?;
    Ok(apps)
}

#[tauri::command]
async fn download_release(
    app: AppHandle,
    request: DownloadRequest,
) -> Result<DownloadResult, String> {
    let client = github_client()?;
    let mut apps = read_apps(&app);
    let index = apps
        .iter()
        .position(|candidate| candidate.id == request.app_id)
        .ok_or_else(|| "App was not found".to_string())?;
    if is_coming_soon_app(&apps[index]) {
        return Err(format!("{} is coming soon.", apps[index].name));
    }
    let repo = apps[index].repo.clone();
    let previous_installed_version = apps[index].installed_version.clone();
    let package_preference = request
        .package_preference
        .clone()
        .unwrap_or_else(|| apps[index].package_preference.clone());
    let releases = fetch_releases(&client, &repo).await?;
    let release = request
        .version
        .as_deref()
        .and_then(|version| {
            releases
                .iter()
                .find(|candidate| candidate.tag_name == version)
        })
        // No specific version: the newest release that has a download for
        // this platform (skips e.g. an older Windows-only pre-release).
        .or_else(|| {
            releases.iter().find(|candidate| {
                best_release_asset(candidate, &package_preference, apps[index].demo_url.is_some())
                    .is_some()
            })
        })
        .or_else(|| releases.first())
        .ok_or_else(|| "No public releases found yet.".to_string())?;
    let asset =
        best_release_asset(release, &package_preference, apps[index].demo_url.is_some()).ok_or_else(
            || match package_preference {
                PackagePreference::Portable => {
                    format!("Selected release does not have a portable {} download asset.", platform_label())
                }
                PackagePreference::Installer => {
                    format!("Selected release does not have a {} installer asset.", platform_label())
                }
            },
        )?;
    let file_name = safe_file_segment(&asset.name);
    let tag_name = release.tag_name.clone();
    let target_dir = default_install_dir()?
        .join(&apps[index].id)
        .join(safe_file_segment(&tag_name));
    fs::create_dir_all(&target_dir).map_err(|err| err.to_string())?;
    let mut target_path = target_dir.join(file_name);

    let response = request_release_asset(&client, asset).await?;
    if !response.status().is_success() {
        return Err(format!("Download failed with {}.", response.status()));
    }
    let bytes = response.bytes().await.map_err(|err| err.to_string())?;
    fs::write(&target_path, &bytes).map_err(|err| err.to_string())?;
    if has_native_executable_extension(&target_path) {
        mark_executable(&target_path)?;
    }

    let is_zip_asset = target_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    let is_wallpaper_package = apps[index].demo_url.is_some() && is_zip_asset;
    let mut extracted_archive = false;
    if is_wallpaper_package {
        cleanup_wallpaper_package_dir(&target_dir, &target_path)?;
    }
    if is_zip_asset && !is_wallpaper_package {
        extract_zip(&target_path, &target_dir)?;
        extracted_archive = true;
    }

    let mut downloaded_name = target_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(package_preference, PackagePreference::Portable)
        && has_native_executable_extension(&target_path)
        && !is_installer_asset_name(&downloaded_name)
    {
        let stable_path = stable_portable_exe_path(&apps[index], &target_dir);
        target_path = move_portable_exe_to_stable_name(&target_path, &stable_path)?;
        downloaded_name = target_path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
    }
    let executable_path = match package_preference {
        PackagePreference::Portable
            if has_native_executable_extension(&target_path)
                && !is_installer_asset_name(&downloaded_name) =>
        {
            Some(target_path.clone())
        }
        PackagePreference::Portable => find_best_launch_path(
            &target_dir,
            &apps[index].id,
            &repo,
            &apps[index].name,
        )?,
        PackagePreference::Installer => None,
    };
    let package_path = if is_wallpaper_package {
        Some(target_path.clone())
    } else {
        None
    };
    if extracted_archive {
        if let Some(executable_path) = executable_path.as_deref() {
            cleanup_redundant_archives_near_launch_path(executable_path);
        } else {
            let _ = fs::remove_file(&target_path);
        }
    }
    let result_file_path = executable_path
        .as_ref()
        .or(package_path.as_ref())
        .unwrap_or(&target_path)
        .to_string_lossy()
        .to_string();

    if let Some(latest_release) = releases.first() {
        apply_release_metadata(&mut apps[index], latest_release, &Utc::now().to_rfc3339());
    }
    apps[index].release_options = release_options(&releases);
    apps[index].package_preference = package_preference;
    apps[index].installed_version = Some(tag_name.clone());
    apps[index].selected_version = Some(tag_name.clone());
    if let Some(executable_path) = executable_path.as_ref() {
        apps[index].executable_path = Some(executable_path.to_string_lossy().to_string());
    }
    if let Some(package_path) = package_path.as_ref() {
        apps[index].package_path = Some(package_path.to_string_lossy().to_string());
        if apps[index].demo_url.is_some() {
            apps[index].executable_path = None;
        }
    }
    add_installed_version(
        &mut apps[index],
        tag_name.clone(),
        executable_path.as_deref(),
        package_path.as_deref(),
    );
    prune_installed_versions(&mut apps[index], previous_installed_version, &tag_name)?;

    save_apps(&app, &apps)?;
    Ok(DownloadResult {
        apps,
        file_path: result_file_path,
        install_folder: target_dir.to_string_lossy().to_string(),
    })
}

fn main() {
    // WebKitGTK's DMA-BUF renderer crashes on Wayland with NVIDIA
    // ("Error 71 (Protocol error) dispatching to Wayland display"). Turn it off
    // unless the user has chosen a value themselves.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    // Inside an AppImage: the runtime's Python/Perl/Qt paths only break child
    // processes (e.g. system python), and its GTK hook forces GDK_BACKEND=x11,
    // which renders through XWayland (blurry or 2x). Prefer native Wayland.
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some() {
        for key in ["PYTHONHOME", "PYTHONPATH", "PYTHONDONTWRITEBYTECODE", "PERLLIB", "QT_PLUGIN_PATH"] {
            std::env::remove_var(key);
        }
        if std::env::var_os("WAYLAND_DISPLAY").is_some()
            && std::env::var("GDK_BACKEND").as_deref() == Ok("x11")
        {
            std::env::set_var("GDK_BACKEND", "wayland,x11");
        }
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            #[cfg(target_os = "linux")]
            ensure_linux_desktop_entry();
            let app_handle = app.handle().clone();
            let apps = read_apps(&app_handle);
            write_capability_provider_catalog_best_effort(&app_handle, &apps);
            if let Some(window) = app.get_webview_window("main") {
                if let Err(error) = apply_initial_window_size(&app_handle, &window) {
                    eprintln!("Failed to initialize window size: {error}");
                }
                let resize_app = app_handle.clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::Resized(size) = event {
                        queue_window_size_persist(resize_app.clone(), *size);
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            refresh_tools_catalog,
            save_settings,
            save_executable,
            get_default_install_dir,
            save_layout,
            reset_layout,
            launch_app,
            select_app_version,
            launch_agent_api_headless,
            open_release_url,
            open_repository_url,
            open_demo_url,
            check_control_center_update,
            open_control_center_release,
            install_control_center_update,
            open_install_folder,
            get_agent_control_info,
            get_capability_provider_catalog,
            get_agent_api_dashboard,
            save_agent_api_port,
            process_agent_control_commands,
            scan_releases,
            scan_app_release,
            download_release,
            languages::get_language_packs,
            languages::refresh_language_packs,
            languages::install_language_pack,
            languages::remove_language_pack,
            languages::open_languages_folder,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Neko Legends Control Center");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    fn release_with(names: &[&str]) -> GitHubRelease {
        GitHubRelease {
            tag_name: "v1".to_string(),
            html_url: String::new(),
            body: None,
            assets: names
                .iter()
                .map(|name| GitHubReleaseAsset {
                    name: name.to_string(),
                    browser_download_url: format!("https://example.invalid/{name}"),
                    url: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn builtin_catalog_matches_the_catalog_file() {
        let file: ToolsCatalog =
            serde_json::from_str(include_str!("../../catalog/tools.json")).expect("catalog file");
        let builtin = builtin_tools_catalog();
        assert_eq!(builtin.catalog_version, file.catalog_version);
        let facts = |catalog: ToolsCatalog| {
            let mut tools: Vec<_> = clean_tools_catalog(catalog)
                .expect("valid catalog")
                .tools
                .into_iter()
                .map(|tool| (tool.id, tool.repo, tool.name, tool.status == ToolStatus::Available, tool.demo_url))
                .collect();
            tools.sort();
            tools
        };
        assert_eq!(facts(builtin), facts(file));
    }

    #[test]
    fn github_login_only_goes_to_this_suites_repos_on_the_github_api() {
        let asset = |url: &str| GitHubReleaseAsset {
            name: "app.AppImage".to_string(),
            browser_download_url: String::new(),
            url: url.to_string(),
        };
        let good = "https://api.github.com/repos/neko-legends/neko-animation/releases/assets/1";
        assert_eq!(private_asset_url(&asset(good)), Some(good));
        for bad in [
            "",
            "https://api.github.com/repos/someone-else/app/releases/assets/1",
            "https://api.github.com.example.com/repos/neko-legends/app/releases/assets/1",
            "http://api.github.com/repos/neko-legends/app/releases/assets/1",
        ] {
            assert_eq!(private_asset_url(&asset(bad)), None, "{bad}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_prefers_appimage_and_ignores_windows_assets() {
        let release = release_with(&[
            "batchlapse.exe",
            "BatchLapse_26.11.7_x64-setup.exe",
            "BatchLapse_26.11.7_amd64.AppImage",
        ]);
        let asset = best_release_asset(&release, &PackagePreference::Portable, false).unwrap();
        assert_eq!(asset.name, "BatchLapse_26.11.7_amd64.AppImage");

        let windows_only = release_with(&["batchlapse.exe", "BatchLapse_26.7.12_x64-setup.exe"]);
        assert!(best_release_asset(&windows_only, &PackagePreference::Portable, false).is_none());
        assert!(best_release_asset(&windows_only, &PackagePreference::Installer, false).is_none());

        let linux_zip = release_with(&["markrush.exe", "markrush-linux-x86_64.zip"]);
        let asset = best_release_asset(&linux_zip, &PackagePreference::Portable, false).unwrap();
        assert_eq!(asset.name, "markrush-linux-x86_64.zip");
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_accepts_plain_zip_only_for_web_packages() {
        let release = release_with(&["StarGaze.zip"]);
        assert!(best_release_asset(&release, &PackagePreference::Portable, false).is_none());
        let asset = best_release_asset(&release, &PackagePreference::Portable, true).unwrap();
        assert_eq!(asset.name, "StarGaze.zip");
    }

    #[cfg(unix)]
    #[test]
    fn linux_executables_are_detected() {
        use std::os::unix::fs::PermissionsExt;
        let root = test_dir("linux-exec");
        let appimage = root.join("Tool_1.0_amd64.AppImage");
        let binary = root.join("tool");
        let data = root.join("notes");
        for path in [&appimage, &binary, &data] {
            fs::write(path, b"x").unwrap();
        }
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_native_executable_file(&appimage));
        assert!(is_native_executable_file(&binary));
        assert!(!is_native_executable_file(&data));
        let _ = fs::remove_dir_all(&root);
    }

    fn test_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "neko-control-center-{name}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn manual_executable_gets_a_selectable_custom_version() {
        let root = test_dir("manual-version");
        let portable_dir = root.join("portable-v2");
        fs::create_dir_all(&portable_dir).unwrap();
        let executable = portable_dir.join("test-app.exe");
        fs::write(&executable, b"test").unwrap();
        let old_executable = root.join("installed.exe");
        fs::write(&old_executable, b"test").unwrap();

        let mut launcher_app = app(
            "test-app",
            "Test App",
            "TestApp",
            "Test app.",
            "#ffffff",
            "TA",
            RELEASED_TOOLS_CATEGORY,
            ToolStatus::Available,
            None,
        );
        launcher_app.installed_versions.push(InstalledVersion {
            version: "v1.0.0".to_string(),
            executable_path: Some(old_executable.to_string_lossy().to_string()),
            package_path: None,
            installed_at: "2026-07-09T00:00:00Z".to_string(),
        });

        let version = manual_version_label(&launcher_app, &executable);
        add_installed_version(&mut launcher_app, version.clone(), Some(&executable), None);
        select_installed_version(&mut launcher_app, &version).unwrap();

        assert_eq!(version, "Custom: portable-v2");
        assert_eq!(
            launcher_app.selected_version.as_deref(),
            Some(version.as_str())
        );
        assert_eq!(
            launcher_app.executable_path.as_deref(),
            Some(executable.to_string_lossy().as_ref())
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn catalog_category_migration_preserves_customization_and_visibility() {
        let default_app = with_previous_categories(
            app(
                "test-app",
                "Test App",
                "TestApp",
                "Test app.",
                "#ffffff",
                "TA",
                FUN_STUFF_CATEGORY,
                ToolStatus::Available,
                None,
            ),
            &[UNDER_DEVELOPMENT_CATEGORY, RELEASED_TOOLS_CATEGORY],
        );

        let mut legacy_app = default_app.clone();
        legacy_app.category = UNDER_DEVELOPMENT_CATEGORY.to_string();
        legacy_app.status = ToolStatus::ComingSoon;
        legacy_app.visible = false;
        let migrated = merge_catalog_apps(vec![legacy_app], vec![default_app.clone()]);
        assert_eq!(migrated[0].category, FUN_STUFF_CATEGORY);
        assert_eq!(migrated[0].status, ToolStatus::Available);
        assert!(!migrated[0].visible);

        let mut incorrectly_promoted_app = default_app.clone();
        incorrectly_promoted_app.category = RELEASED_TOOLS_CATEGORY.to_string();
        let repaired =
            merge_catalog_apps(vec![incorrectly_promoted_app], vec![default_app.clone()]);
        assert_eq!(repaired[0].category, FUN_STUFF_CATEGORY);

        let mut customized_app = default_app.clone();
        customized_app.category = "My Favorites".to_string();
        let customized = merge_catalog_apps(vec![customized_app], vec![default_app]);
        assert_eq!(customized[0].category, "My Favorites");
    }

    #[test]
    fn release_promotion_keeps_the_catalog_category() {
        let mut launcher_app = app(
            "test-app",
            "Test App",
            "TestApp",
            "Test app.",
            "#ffffff",
            "TA",
            FUN_STUFF_CATEGORY,
            ToolStatus::ComingSoon,
            None,
        );
        promote_released_app(&mut launcher_app);
        assert_eq!(launcher_app.status, ToolStatus::Available);
        assert_eq!(launcher_app.category, FUN_STUFF_CATEGORY);
    }

    #[test]
    fn source_install_launcher_quotes_the_appimage_path() {
        let script = source_install_launcher_script(Path::new("/home/it's me/Neko.AppImage"));
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("exec '/home/it'\\''s me/Neko.AppImage' \"$@\""));
    }

    #[test]
    fn saved_layouts_drop_the_under_development_section() {
        let categories = normalize_categories(vec![
            RELEASED_TOOLS_CATEGORY.to_string(),
            UNDER_DEVELOPMENT_CATEGORY.to_string(),
            "My Favorites".to_string(),
        ]);
        assert_eq!(categories, vec![RELEASED_TOOLS_CATEGORY.to_string(), "My Favorites".to_string()]);
        assert!(!default_categories().iter().any(|category| is_under_development_category(category)));
    }

    #[test]
    fn released_app_leaves_under_development() {
        let mut launcher_app = app(
            "test-app",
            "Test App",
            "TestApp",
            "Test app.",
            "#ffffff",
            "TA",
            UNDER_DEVELOPMENT_CATEGORY,
            ToolStatus::ComingSoon,
            None,
        );
        promote_released_app(&mut launcher_app);
        assert_eq!(launcher_app.status, ToolStatus::Available);
        assert_eq!(launcher_app.category, RELEASED_TOOLS_CATEGORY);
    }

    #[test]
    fn saved_under_development_follows_the_catalog_once_released() {
        let catalog_app = app(
            "test-app",
            "Test App",
            "TestApp",
            "Test app.",
            "#ffffff",
            "TA",
            RELEASED_TOOLS_CATEGORY,
            ToolStatus::Available,
            None,
        );
        let mut saved_app = catalog_app.clone();
        saved_app.category = UNDER_DEVELOPMENT_CATEGORY.to_string();
        saved_app.latest_version = Some("v1.0.0".to_string());
        let merged = merge_catalog_apps(vec![saved_app], vec![catalog_app]);
        assert_eq!(merged[0].category, RELEASED_TOOLS_CATEGORY);
        assert_eq!(merged[0].status, ToolStatus::Available);
    }

    #[test]
    fn capability_catalog_keeps_discovery_states_independent() {
        let root = test_dir("states");
        let executable = root.join("installed.exe");
        fs::write(&executable, b"test").unwrap();
        let mut catalog_app = app(
            "test-app",
            "Test App",
            "TestApp",
            "Test app.",
            "#ffffff",
            "TA",
            RELEASED_TOOLS_CATEGORY,
            ToolStatus::Available,
            None,
        );
        catalog_app.latest_version = Some("v2.0.0".to_string());
        let mut installed_app = catalog_app.clone();
        installed_app.executable_path = Some(executable.to_string_lossy().to_string());
        installed_app.installed_version = Some("v1.0.0".to_string());
        installed_app.installed_versions = vec![InstalledVersion {
            version: "v1.0.0".to_string(),
            executable_path: installed_app.executable_path.clone(),
            package_path: None,
            installed_at: "2026-07-09T00:00:00Z".to_string(),
        }];
        let mut api = default_agent_api_entry("test-app", "Test App", 54321, "127.0.0.1", "Test");
        api.enabled = true;
        api.last_seen = Some("2026-07-09T00:00:00Z".to_string());

        let apps = capability_catalog_apps(&[catalog_app], &[installed_app], &[api]);
        let result = &apps[0];
        assert!(result.cataloged);
        assert!(result.installed);
        assert!(result.api_configured);
        assert!(!result.api_reachable);
        assert!(!result.provider_ready);
        assert!(result.update_available);
        assert!(result
            .agent_api
            .as_ref()
            .is_some_and(|api| api.reachability_checked_at.is_none()));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capability_catalog_uses_union_and_stable_order() {
        let catalog_app = app(
            "catalog-only",
            "Catalog Only",
            "CatalogOnly",
            "Catalog app.",
            "#ffffff",
            "CO",
            RELEASED_TOOLS_CATEGORY,
            ToolStatus::Available,
            None,
        );
        let api = default_agent_api_entry("api-only", "API Only", 54322, "127.0.0.1", "Test");
        let apps = capability_catalog_apps(&[catalog_app], &[], &[api]);

        assert_eq!(
            apps.iter()
                .map(|app| app.app_id.as_str())
                .collect::<Vec<_>>(),
            vec!["api-only", "catalog-only"]
        );
        assert!(!apps[0].cataloged);
        assert!(apps[0].agent_api_registered);
        assert!(apps[1].cataloged);
        assert!(!apps[1].agent_api_registered);
    }

    #[test]
    fn advertised_actions_match_existing_file_commands_and_app_capabilities() {
        let actions = capability_file_commands()
            .into_iter()
            .map(|command| command.action)
            .collect::<Vec<_>>();
        assert_eq!(
            actions,
            vec![
                "status",
                "scan",
                "download",
                "update",
                "launch",
                "openFolder"
            ]
        );
        let ids = control_center_capabilities()
            .into_iter()
            .map(|capability| capability["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![
                "app.catalog.list",
                "app.status.read",
                "app.release.scan",
                "app.install",
                "app.update",
                "app.launch",
                "app.folder.open",
                "app.agent-api-launch",
            ]
        );
    }

    #[test]
    fn serialized_catalog_is_credential_free_and_omits_local_artifact_paths() {
        let root = test_dir("credentials");
        let catalog = ToolsCatalog {
            catalog_version: 18,
            updated_at: Some("2026-07-09".to_string()),
            tools: vec![app(
                "test-app",
                "Test App",
                "TestApp",
                "Test app.",
                "#ffffff",
                "TA",
                RELEASED_TOOLS_CATEGORY,
                ToolStatus::Available,
                None,
            )],
        };
        let mut installed = catalog.tools[0].clone();
        installed.executable_path = Some("C:\\secret\\test.exe".to_string());
        installed.package_path = Some("C:\\secret\\test.zip".to_string());
        let registry = AgentApiRegistry {
            updated_at: "2026-07-09T00:00:00Z".to_string(),
            apps: Vec::new(),
        };
        let document =
            build_capability_provider_catalog("1.0.0", &catalog, &[installed], &registry);
        let raw = serde_json::to_string(&document).unwrap();
        for forbidden in [
            "bearerToken",
            "apiKey",
            "cookie",
            "executablePath",
            "packagePath",
            "C:\\\\secret",
            "agentApiRegistryPath",
            "agentControlRoot",
        ] {
            assert!(
                !raw.contains(forbidden),
                "found forbidden field/value: {forbidden}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capability_catalog_rebuilds_only_safe_local_registry_urls() {
        let safe = safe_catalog_agent_api_transport("0.0.0.0", 9876);
        assert_eq!(safe.0.as_deref(), Some("0.0.0.0"));
        assert_eq!(safe.1.as_deref(), Some("http://127.0.0.1:9876"));
        assert_eq!(
            safe.2.as_deref(),
            Some("http://127.0.0.1:9876/openapi.json")
        );

        let unsafe_transport = safe_catalog_agent_api_transport("user:secret@example.com", 9876);
        assert_eq!(unsafe_transport, (None, None, None));
    }

    #[test]
    fn serialized_fixture_matches_the_eva_core_catalog_contract() {
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tests/fixtures/capability-provider-catalog.v1.json"
        ));
        let fixture: CapabilityProviderCatalog = serde_json::from_str(raw).unwrap();
        let value = serde_json::to_value(&fixture).unwrap();

        assert_eq!(value["schemaVersion"], CAPABILITY_PROVIDER_SCHEMA_VERSION);
        assert!(value["apps"].is_array());
        assert!(value["fileCommands"].is_array());
        assert!(value["capabilities"].is_array());
        assert!(value.get("applications").is_none());
        assert!(value["sources"].get("agentApiRegistryPath").is_none());
        assert!(value["sources"].get("agentControlRoot").is_none());
        assert_eq!(value["apps"][0]["apiReachable"], false);
        assert_eq!(value["apps"][0]["providerReady"], false);
        assert_eq!(
            fixture
                .capabilities
                .iter()
                .map(|capability| capability["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec![
                "app.catalog.list",
                "app.status.read",
                "app.release.scan",
                "app.install",
                "app.update",
                "app.launch",
                "app.folder.open",
                "app.agent-api-launch",
            ]
        );
    }

    #[test]
    fn atomic_json_write_replaces_destination_and_removes_temp_file() {
        let root = test_dir("atomic");
        let path = root.join(CAPABILITY_PROVIDER_CATALOG_FILE);
        write_json_file_atomic(&path, &serde_json::json!({ "version": 1 })).unwrap();
        write_json_file_atomic(&path, &serde_json::json!({ "version": 2 })).unwrap();

        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["version"], 2);
        assert!(!path.with_extension("json.tmp").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
