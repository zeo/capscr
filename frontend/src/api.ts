import { invoke } from "./host";

export type CaptureMode = "region" | "window" | "fullscreen" | "active-monitor";
export type PostAction =
  | "clipboard"
  | "save-file"
  | "upload"
  | "save-and-clipboard"
  | "open-editor"
  | "annotate"
  | "prompt"
  | "do-nothing";

export interface HdrConfig {
  brightness_nits: number;
  user_brightness_scale: number;
  output_format: "pq" | "hlg";
}

export interface OutputConfig {
  directory: string;
  format: "Png" | "Jpeg" | "Gif" | "Webp" | "Bmp" | "Avif" | "Jxl";
  quality: number;
  filename_template: string;
  preserve_hdr: boolean;
}

export interface CaptureConfig {
  show_cursor: boolean;
  delay_ms: number;
  gif_fps: number;
  gif_max_duration_secs: number;
  video_fps: number;
  video_quality: "High" | "Balanced" | "Compact";
  hdr: HdrConfig;
  record_audio: boolean;
  record_mic: boolean;
  gif: GifOptions;
  video_encoder: VideoEncoder;
}

export type VideoEncoder = "Auto" | "Software" | "Nvenc" | "Qsv" | "Amf";

export interface GifOptions {
  scale_percent: number;
  max_width: number;
  colors: number;
  dither: boolean;
  palette: "Global" | "PerFrame";
  diff_frames: boolean;
  engine: "Builtin" | "Ffmpeg";
}

export interface SftpConfig {
  host: string;
  port: number;
  username: string;
  /** plaintext password as typed by the user. on every save, set_config
   *  moves this into password_encrypted via the platform secret store
   *  (DPAPI on windows, Secret Service on linux) and clears it from disk.
   *  An empty string here means "keep the current vault" */
  password: string;
  /** secret-store blob */
  password_encrypted: string;
  remote_dir: string;
  public_url_template: string;
  /** absolute filesystem path to an OpenSSH-format private key. blank = use
   *  password auth */
  private_key_path: string;
  /** passphrase for an encrypted key. same vault treatment as `password` */
  private_key_passphrase: string;
  /** secret-store passphrase blob */
  private_key_passphrase_encrypted: string;
}

export interface S3Config {
  bucket: string;
  region: string;
  endpoint: string;
  access_key_id: string;
  secret_access_key: string;
  secret_access_key_encrypted: string;
  public_url_template: string;
}

export interface UploadConfig {
  destination: "Imgur" | "Custom" | "Sftp" | "S3" | "Plugin";
  copy_url_to_clipboard: boolean;
  custom_url: string;
  custom_form_name: string;
  custom_response_path: string;
  imgur_client_id: string;
  sftp: SftpConfig;
  s3: S3Config;
  plugin: string;
}

export interface UploadPlugin {
  id: string;
  name: string;
}

export interface UiConfig {
  theme: "Light" | "Dark";
  show_notifications: boolean;
  copy_to_clipboard: boolean;
  close_behavior: "minimize-to-tray" | "minimize-to-taskbar" | "exit";
  auto_start: boolean;
  check_updates_on_launch: boolean;
  save_clipboard_to_history: boolean;
  tray_hint_dismissed: boolean;
  free_memory_when_hidden: boolean;
}

export interface CaptureTask {
  id: string;
  name: string;
  hotkey: string;
  capture_mode: "region" | "region-last" | "window" | "fullscreen" | "active-monitor" | "region-gif" | "region-mp4";
  post_action:
    | "clipboard"
    | "save-file"
    | "upload"
    | "save-and-clipboard"
    | "open-editor"
    | "annotate"
    | "prompt"
    | "do-nothing"
    | "copy-text";
  target_destination?: "imgur" | "custom" | "sftp" | "s3" | null;
  // per-task pre-capture delay in ms; null falls back to the global delay
  delay_ms?: number | null;
}

export interface AppConfig {
  output: OutputConfig;
  capture: CaptureConfig;
  hotkeys: {
    screenshot: string;
    record_gif: string;
    pause_recording: string;
    disabled_globally: boolean;
    // linux evdev opt-in; absent means unresolved (backend migrates it)
    advanced_input?: boolean | null;
  };
  ui: UiConfig;
  post_capture: {
    action: PostAction;
    open_file_after_save: boolean;
    play_sound: boolean;
  };
  upload: UploadConfig;
  capture_tasks: CaptureTask[];
}

export interface HistoryEntry {
  path: string;
  filename: string;
  size_bytes: number;
  modified_unix: number;
  is_gif: boolean;
  is_mp4: boolean;
  has_hdr: boolean;
  uploads: UploadSummary[];
}

type LatestCapture = Pick<HistoryEntry, "path" | "filename">;

export interface UploadSummary {
  url: string;
  destination: string;
  uploaded_unix: number;
  deletable: boolean;
}

export interface InstalledPlugin {
  id: string;
  name: string;
  version: string;
  description: string;
  enabled: boolean;
  has_settings: boolean;
  capabilities: string[];
}

export type PluginSettingValue = string | number | boolean;

export interface PluginSettingSpec {
  key: string;
  label: string;
  type: "string" | "bool" | "number" | "choice";
  default: PluginSettingValue | null;
  choices: string[];
  secret: boolean;
}

export interface PluginSettings {
  specs: PluginSettingSpec[];
  values: Record<string, PluginSettingValue>;
}

export interface RegistryEntry {
  id: string;
  name: string;
  version: string;
  description: string;
  author: string;
  homepage: string;
  download_url: string;
  sha256: string;
  size_bytes: number;
  tags: string[];
  min_capscr_version: string;
  license: string;
  compatible: boolean;
}

export interface UpdateInfo {
  version: string;
  current_version: string;
  notes: string | null;
  install_kind: "in-place" | "external" | "deb" | "rpm";
  // for deb/rpm: direct link to the matching release asset
  download_url?: string;
}

export interface HotkeyStatusEntry {
  task_id: string;
  status: "live" | "failed";
  reason: string | null;
  // the desktop's description of the effective trigger (portal backend)
  effective_trigger?: string;
}

export interface EvdevStatus {
  enabled: boolean;
  readable_device_count: number;
  dev_input_exists: boolean;
}

export interface GnomeCompanionStatus {
  on_gnome: boolean;
  active: boolean;
  installed: boolean;
}

export interface HotkeyDiagnostics {
  disabled_globally: boolean;
  // which mechanism owns keyboard hotkeys: ll_hook | x11 | portal | evdev | none
  backend: string;
  statuses: HotkeyStatusEntry[];
  hook?: HookTelemetrySnapshot;
}

export interface HookTelemetrySnapshot {
  installed: boolean;
  enabled: boolean;
  registered_count: number;
  registered: { task_id: string; vk: number; mods: number }[];
  calls_total: number;
  keydown_calls: number;
  matched_calls: number;
  dispatch_sent: number;
  dispatch_dropped: number;
  last_vk: number;
  last_mods: number;
}

export interface SftpKnownHost {
  host_port: string;
  fingerprint: string;
  first_seen_unix: number;
}

export interface TestStep {
  step: string;
  ok: boolean;
  detail: string;
}

export interface ConnectionTestReport {
  destination: string;
  overall_ok: boolean;
  steps: TestStep[];
}

export const api = {
  getConfig: () => invoke<AppConfig>("get_config"),
  getDefaultConfig: () => invoke<AppConfig>("get_default_config"),
  setConfig: (config: AppConfig) => invoke<AppConfig>("set_config", { config }),
  setCaptureTasks: (captureTasks: CaptureTask[]) =>
    invoke<CaptureTask[]>("set_capture_tasks", { captureTasks }),
  acknowledgeHubClose: (requestId: string) =>
    invoke<boolean>("acknowledge_hub_close", { requestId }),
  completeHubClose: (forceExit: boolean) =>
    invoke<void>("complete_hub_close", { forceExit }),
  takeScreenshot: (mode: CaptureMode, post: PostAction) =>
    invoke<void>("take_screenshot", { mode, post }),
  listCaptures: () => invoke<HistoryEntry[]>("list_captures"),
  latestCapture: () => invoke<LatestCapture | null>("latest_capture"),
  historyThumbnail: (path: string) => invoke<string>("history_thumbnail", { path }),
  deleteCapture: (path: string) => invoke<void>("delete_capture", { path }),
  copyCaptureToClipboard: (path: string) =>
    invoke<void>("copy_capture_to_clipboard", { path }),
  deleteRemoteUpload: (path: string, url: string) =>
    invoke<boolean>("delete_remote_upload", { path, url }),
  reuploadCapture: (path: string) =>
    invoke<{ url: string; delete_url: string | null }>("reupload_capture", { path }),
  openInExplorer: (path: string) => invoke<void>("open_in_explorer", { path }),
  trimRecording: (path: string, startSecs: number, endSecs: number, fast: boolean) =>
    invoke<string>("trim_recording", { path, startSecs, endSecs, fast }),
  exportGif: (
    path: string,
    startSecs: number,
    endSecs: number,
    fps: number,
    maxWidth: number,
  ) => invoke<string>("export_gif", { path, startSecs, endSecs, fps, maxWidth }),
  gifDuration: (path: string) => invoke<number>("gif_duration", { path }),

  listInstalledPlugins: () => invoke<InstalledPlugin[]>("list_installed_plugins"),
  listUploadPlugins: () => invoke<UploadPlugin[]>("list_upload_plugins"),
  pluginLoadErrors: () => invoke<string[]>("plugin_load_errors"),
  reloadPlugins: () => invoke<string[]>("reload_plugins"),
  pluginSettings: (id: string) => invoke<PluginSettings>("plugin_settings", { id }),
  setPluginSettings: (id: string, values: Record<string, PluginSettingValue>) =>
    invoke<void>("set_plugin_settings", { id, values }),
  pickOutputDir: () => invoke<AppConfig | null>("pick_output_dir"),
  setOutputDir: (path: string) => invoke<AppConfig | null>("set_output_dir", { path }),
  takeStartupNotices: () => invoke<string[]>("take_startup_notices"),
  openPluginsFolder: () => invoke<void>("open_plugins_folder"),
  setAutostart: (enabled: boolean) => invoke<void>("set_autostart", { enabled }),
  getAutostart: () => invoke<boolean>("get_autostart"),
  uploadFile: (path: string) =>
    invoke<{ url: string; delete_url: string | null }>("upload_file", { path }),
  openEditor: (path: string) => invoke<void>("open_editor", { path }),
  checkForUpdates: () => invoke<UpdateInfo | null>("check_for_updates"),
  installUpdate: () => invoke<void>("install_update"),
  isHdrCapture: (path: string) => invoke<boolean>("is_hdr_capture", { path }),
  marketplaceBrowse: () => invoke<RegistryEntry[]>("marketplace_browse"),
  // resolves true when the plugin was installed disabled pending the user's
  // review of its declared capabilities
  marketplaceInstall: (id: string) => invoke<boolean>("marketplace_install", { id }),
  marketplaceUninstall: (id: string) => invoke<void>("marketplace_uninstall", { id }),
  togglePluginEnabled: (id: string, enabled: boolean) =>
    invoke<void>("toggle_plugin_enabled", { id, enabled }),
  hotkeyDiagnostics: () => invoke<HotkeyDiagnostics>("hotkey_diagnostics"),
  evdevStatus: () => invoke<EvdevStatus>("evdev_status"),
  gnomeCompanionStatus: () => invoke<GnomeCompanionStatus>("gnome_companion_status"),
  hdrPipelineSupported: () => invoke<boolean>("hdr_pipeline_supported"),
  installGnomeCompanion: () => invoke<GnomeCompanionStatus>("install_gnome_companion"),
  portalRebindShortcuts: () => invoke<void>("portal_rebind_shortcuts"),
  pinManualDrag: () => invoke<boolean>("pin_manual_drag"),
  pinMoveBy: (label: string, dx: number, dy: number) =>
    invoke<void>("pin_move_by", { label, dx, dy }),
  dismissTrayHint: () => invoke<void>("dismiss_tray_hint"),
  setHotkeysDisabled: (disabled: boolean) =>
    invoke<void>("set_hotkeys_disabled", { disabled }),
  startHotkeyCapture: () => invoke<void>("start_hotkey_capture"),
  cancelHotkeyCapture: () => invoke<void>("cancel_hotkey_capture"),
  sftpKnownHosts: () => invoke<SftpKnownHost[]>("sftp_known_hosts"),
  sftpForgetHost: (hostPort: string) =>
    invoke<boolean>("sftp_forget_host", { hostPort }),
  testUploadConnection: (
    destination: "Sftp" | "Imgur" | "Custom" | "S3",
    config: AppConfig,
  ) => invoke<ConnectionTestReport>("test_upload_connection", { destination, config }),
  fireTask: (taskId: string) => invoke<void>("fire_task", { taskId }),
  stopRecording: () => invoke<void>("stop_recording"),
  videoEncoderSupport: () =>
    invoke<{ ffmpeg: boolean; hardware: VideoEncoder[] }>("video_encoder_support"),
  runOcr: (path: string) => invoke<string>("run_ocr", { path }),
  pinImage: (path: string) => invoke<void>("pin_image", { path }),
  getPinnedImagePath: (label: string) => invoke<string | null>("get_pinned_image_path", { label }),
};
