import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

/** Linux, where the GPU runs through Vulkan; Windows otherwise (DirectML). */
export const isLinux = navigator.userAgent.includes('Linux');
/** How the text names the operating system: "Igual ao Windows", "Iniciar com o sistema". */
export const SYSTEM = isLinux ? 'sistema' : 'Windows';

export interface Status {
  stage: 'starting' | 'downloading_model' | 'loading_model' | 'ready' | 'error';
  error: string | null;
  extension_connected: boolean;
  live_meeting: string | null;
  /** The model being downloaded, loaded or used. */
  model: string;
  /** Whether this run keeps only the platform's captions. */
  mode: Mode;
  /** Where the loaded model runs; null while it is not loaded: before a meeting page opens, and again some minutes after the last meeting. */
  device: Device | null;
  /**
   * What went wrong with the GPU chosen in the settings. With the stage
   * "error", the model did not load; with the device still the GPU, an
   * utterance was lost; otherwise the model runs on the CPU instead.
   */
  gpu_error: string | null;
  /** The GPU worked when the model loaded and failed later. */
  gpu_failed_in_use: boolean;
  /** How fast the model ran a trial on the device in use; null until it has loaded. */
  speed_trial: Speed | null;
  /** The latest utterance transcribed. */
  speed_last: Speed | null;
  /** Every utterance transcribed on the device in use. */
  speed_total: Speed;
  /** Bytes present and total while the model downloads. */
  download: [number, number] | null;
  /** The model is moving to another device or another model: nothing is transcribed meanwhile, the captions go on. */
  switching: boolean;
  /** Why the last move failed; the model stayed where it was. */
  switch_error: string | null;
  /** The microphone is open and dictation is listening. */
  dictating: boolean;
  /** The dictation going on, once something was said in it. */
  live_dictation: string | null;
  /** Why the last dictation could not start or had to stop. */
  dictation_error: string | null;
}

export type Device = 'cpu' | 'gpu';

/** How long a stretch of audio was and how long it took to transcribe. */
export interface Speed {
  audio_ms: number;
  took_ms: number;
}

/** What the graphics card is doing for the app. */
export interface GpuStats {
  name: string;
  /** Bytes of video memory the app holds. */
  memory_used: number;
  /** The card's own memory, in bytes; small or zero for one that shares the computer's. */
  memory_total: number;
  /** How busy the app kept the card since the previous reading, 0 to 100; null on the first. */
  usage: number | null;
}

/** What the app's process occupies. */
export interface Resources {
  /** Bytes of the computer's memory; null where it cannot be read. */
  memory_used: number | null;
  /** Null unless the model runs on the graphics card. */
  gpu: GpuStats | null;
}

export interface ModelInfo {
  name: string;
  size_bytes: number;
  /** False for models that only run on the CPU. */
  gpu: boolean;
  downloaded: boolean;
  /** The web page its files come from. */
  page: string;
}

export interface Meeting {
  id: string; // UUID
  platform: string;
  code: string;
  title: string;
  started_ms: number;
  ended_ms: number | null;
  segments: number;
  /** When the last words or caption ended; the start if there are none. */
  last_activity_ms: number;
}

export interface Segment {
  id: number;
  meeting_id: string;
  start_ms: number;
  end_ms: number;
  /** The audio track it was heard on: 0 is the microphone. */
  stream: number;
  speaker: string;
  speaker_key: string;
  text: string;
  /** Written in the meeting's chat, not said: `start_ms` is when it was sent. */
  chat: boolean;
}

export interface Caption {
  device_id: string;
  speaker: string | null;
  first_ms: number;
  last_ms: number;
  text: string;
}

/** Where the text of a meeting comes from: a model on this computer, or only the platform's own captions. */
export type Mode = 'local' | 'captions';

/** A graphics card the computer has. */
export interface GpuInfo {
  name: string;
  /** NVIDIA, AMD, Intel... */
  vendor: string;
  /** The card's own memory, in bytes; small or zero for one that shares the computer's. */
  vram: number;
  /** Computer memory the card may borrow, in bytes. */
  shared_memory: number;
  driver: string | null;
  integrated: boolean;
}

/** What the first-run setup finds out about the computer, and what it suggests. */
export interface HardwareReport {
  /** The one with most memory first; empty when none was found. */
  gpus: GpuInfo[];
  cpu_threads: number;
  /** Bytes of the computer's memory. */
  ram_total: number | null;
  recommended_device: Device;
  recommended_model: string;
  /** One line saying why. */
  reason: string;
}

/** The developer mode, turned on from inside the app. The three below only count while `enabled`. */
export interface DevSettings {
  enabled: boolean;
  /** Keep every message from the extension, and ask it for every data-channel frame it sees. */
  dump_events: boolean;
  /** Keep the audio of every track. */
  dump_audio: boolean;
  /** Keep what the app made of the meeting, next to the dump. */
  save_transcripts: boolean;
}

export interface Settings {
  /** False until the first-run setup is finished. */
  setup_done: boolean;
  mode: Mode;
  autostart: boolean;
  minimize_to_tray: boolean;
  close_to_tray: boolean;
  device: Device;
  /** Whether the CPU takes over when the GPU cannot be used or fails in use. */
  cpu_fallback: boolean;
  model: string;
  /** The microphone to dictate with; null for the system's default. */
  microphone: string | null;
  /** AI agents may read the meetings through `entmoot mcp`. */
  mcp: boolean;
  dev: DevSettings;
  /** Where to tell that a meeting started or ended. */
  webhooks: Webhook[];
}

export interface WebhookHeader {
  name: string;
  value: string;
}

/** The events a webhook can subscribe to. */
export type WebhookEvent = 'meeting.ended' | 'meeting.started';

export type SignatureEncoding = 'hex' | 'base64';

export interface Webhook {
  id: string;
  name: string;
  url: string;
  events: WebhookEvent[];
  /** Signs the body (HMAC-SHA256); the receiver checks it. */
  secret: string;
  /** Values take {timestamp}, {delivery_id}, {event} and {signature}. */
  headers: WebhookHeader[];
  /** Header that carries the configurable signature; empty means none. */
  signature_header: string;
  /** Template of what is signed: {timestamp}, {delivery_id}, {event}, {body}. */
  signature_payload: string;
  /** Written before the signature, e.g. `sha256=`. */
  signature_prefix: string;
  signature_encoding: SignatureEncoding;
  /** Puts the whole transcript in the body. */
  include_transcript: boolean;
  enabled: boolean;
  /** Also told of meetings the app closed without the call having ended. */
  interrupted: boolean;
}

/** What an AI agent's settings need to reach the meetings. */
export interface McpSetup {
  /** For Claude Desktop, Cursor and others that read an `mcpServers` object. */
  json: string;
  /** The one-line command for Claude Code. */
  claude_code: string;
}

export type EngineEvent =
  | { type: 'segment' } & Segment
  | { type: 'echo'; segment_id: number }
  /** A caption line of the meeting going on, new or revised; `key` is the line's. */
  | ({ type: 'caption'; key: string } & Caption)
  | { type: 'meeting_started'; meeting_id: string }
  | { type: 'meeting_updated'; meeting_id: string }
  /** `restarted`: the engine restarted for new settings and the call goes on. */
  | { type: 'meeting_saved'; meeting_id: string; ending: 'ended' | 'interrupted' | 'restarted' }
  /** The meeting ended with nothing said and is gone. */
  | { type: 'meeting_discarded'; meeting_id: string }
  /** The microphone is open. */
  | { type: 'dictation_on' }
  /** The first words were stored; the dictation is a meeting from now on. */
  | { type: 'dictation_started'; meeting_id: string }
  /** Everything said is stored; no id when nothing was said. */
  | { type: 'dictation_ended'; meeting_id: string | null }
  /** How loud the microphone is, 0 to 1; many times a second. */
  | { type: 'dictation_level'; level: number }
  | { type: 'dictation_failed'; error: string }
  | { type: 'waiting' | 'loading_model' | 'load_failed' | 'listening'| 'listening_captions_only' | 'gpu_failed' | 'switching' | 'switched' | 'switch_failed' | 'transcribed' | 'extension_connected' | 'extension_disconnected' };

export const api = {
  status: () => invoke<Status>('status'),
  meetings: () => invoke<Meeting[]>('meetings'),
  transcript: (meetingId: string) => invoke<Segment[]>('transcript', { meetingId }),
  captions: (meetingId: string) => invoke<Caption[]>('captions', { meetingId }),
  search: (query: string) => invoke<Segment[]>('search', { query }),
  deleteMeeting: (meetingId: string) => invoke<void>('delete_meeting', { meetingId }),
  /** Removes every meeting but the one happening now; resolves to how many went. */
  deleteAllMeetings: () => invoke<number>('delete_all_meetings'),
  /** Opens, in the browser, the page a model is downloaded from. */
  openModelPage: (name: string) => invoke<void>('open_model_page', { name }),
  /** Asks where to save the meeting as Markdown; resolves to the file, or null when the user gave up. */
  exportMeeting: (meetingId: string, captions: boolean) => invoke<string | null>('export_meeting', { meetingId, captions }),
  /** Asks where to save a zip with every meeting; null when the user gave up, no file when no meeting has text. */
  meetingText: (meetingId: string, captions: boolean) => invoke<string>('meeting_text', { meetingId, captions }),
  exportAll: () => invoke<{ file: string | null; meetings: number } | null>('export_all'),
  settings: () => invoke<Settings>('settings'),
  /** `allowLive` confirms moving the model during a meeting, which leaves it without transcription for a few seconds. */
  setSettings: (settings: Settings, allowLive = false) => invoke<void>('set_settings', { settings, allowLive }),
  models: () => invoke<ModelInfo[]>('model_list'),
  /** Looks for the graphics card and the memory; takes a moment. */
  hardware: () => invoke<HardwareReport>('hardware'),
  /** Loads the model again, to give the GPU another chance after it failed. */
  restartEngine: () => invoke<void>('restart_engine'),
  /** The settings to paste into an AI agent so it can start the MCP server. */
  mcpSetup: () => invoke<McpSetup>('mcp_setup'),
  /** Sends a `webhook.test` to the webhook as given, saved or not; resolves to the result's text and rejects with the error's. */
  webhookTest: (config: Webhook) => invoke<string>('webhook_test', { config }),
  /** A new secret to sign a webhook's body with. */
  webhookNewSecret: () => invoke<string>('webhook_new_secret'),
  /** Opens, in the file explorer, the folder the developer mode keeps its meetings in; resolves to its path. */
  openRecordings: () => invoke<string>('open_recordings'),
  /** Minimizes the window, or hides it in the tray when the settings say so. */
  /** Shrinks the window to 350×560 for compact mode, or gives back the size it had before. */
  setCompact: (compact: boolean) => invoke<void>('set_compact', { compact }),
  /** The names of the microphones, the system's default first. */
  microphones: () => invoke<string[]>('microphones'),
  /** Opens the microphone and starts transcribing; whether it worked comes as events. */
  dictationStart: () => invoke<void>('dictation_start'),
  minimizeWindow: () => invoke<void>('minimize_window'),
  dictationStop: () => invoke<void>('dictation_stop'),
  /** The card's usage is measured between one call and the next. */
  resources: () => invoke<Resources>('resources'),
  onStatus: (fn: (s: Status) => void): Promise<UnlistenFn> => listen<Status>('status', (e) => fn(e.payload)),
  onEngine: (fn: (e: EngineEvent) => void): Promise<UnlistenFn> => listen<EngineEvent>('engine', (e) => fn(e.payload)),
};
