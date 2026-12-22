import * as readline from "node:readline";

export interface Modifiers {
  shift: boolean;
  ctrl: boolean;
  alt: boolean;
  meta: boolean;
}

export type KeyCode =
  | { type: "char"; value: string }
  | { type: "f"; value: number }
  | { type: "enter" }
  | { type: "escape" }
  | { type: "backspace" }
  | { type: "tab" }
  | { type: "back_tab" }
  | { type: "delete" }
  | { type: "insert" }
  | { type: "home" }
  | { type: "end" }
  | { type: "page_up" }
  | { type: "page_down" }
  | { type: "left" }
  | { type: "right" }
  | { type: "up" }
  | { type: "down" }
  | { type: "space" };

export interface MouseEvent {
  kind: "down" | "up" | "move" | "drag" | "wheel";
  button:
    | "left"
    | "middle"
    | "right"
    | "wheel_up"
    | "wheel_down"
    | "wheel_left"
    | "wheel_right"
    | "none";
  x_px: number;
  y_px: number;
  modifiers: Modifiers;
  delta_x: number;
  delta_y: number;
}

export type EngineInputEvent =
  | { type: "key_down"; code: KeyCode; modifiers: Modifiers; repeat: boolean }
  | { type: "key_up"; code: KeyCode; modifiers: Modifiers }
  | { type: "mouse"; mouse: MouseEvent }
  | { type: "mouse_leave" };

export interface ViewportSpec {
  width_px: number;
  height_px: number;
  dpr: number;
}

export interface ProxyConfig {
  mode: "direct" | "fixed_servers" | "system";
  proxy_rules: string;
  proxy_bypass_rules: string;
}

export type DownloadAction =
  | { kind: "reveal"; path: string }
  | { kind: "cancel"; id: string }
  | { kind: "retry"; id: string; partition: string; url: string; source: number | null };

export interface DocumentPolicy {
  blocker: boolean | null;
  no_script: boolean | null;
  start_scripts: string[];
  end_scripts: string[];
}

export interface DevToolsRequest {
  type: "create_devtools";
  req_id: number;
  buffer_id: number;
  runtime_gen: number;
  target_id: number;
  target_gen: number;
  viewport: ViewportSpec;
  gpu_osr: boolean;
  max_fps: number;
  allow_partial?: boolean;
}

export type EngineRequest =
  | DevToolsRequest
  | { type: "set_devtools_theme"; req_id: number; buffer_id: number; runtime_gen: number; dark: boolean }
  | { type: "respond_document_policy"; req_id: number; policy: DocumentPolicy }
  | { type: "control_download"; req_id: number; action: DownloadAction }
  | {
      type: "create_runtime";
      req_id: number;
      buffer_id: number;
      runtime_gen: number;
      partition: string;
      url: string;
      viewport: ViewportSpec;
      permission_profile?: string | null;
      allowed_permissions?: [string, string, string][];
      user_agent?: string | null;
      gpu_osr: boolean;
      max_fps: number;
      blocker_enabled: boolean;
      no_script_enabled: boolean;
      allow_partial?: boolean;
    }
  | {
      type: "destroy_runtime";
      buffer_id: number;
      runtime_gen: number;
      req_id: number;
    }
  | { type: "adopt_popup"; req_id: number; popup_id: number; buffer_id: number | null; runtime_gen: number }
  | { type: "release_partition"; req_id: number; partition: string }
  | { type: "navigate"; buffer_id: number; runtime_gen: number; url: string }
  | { type: "history_step"; buffer_id: number; runtime_gen: number; delta: number }
  | { type: "reload"; buffer_id: number; runtime_gen: number; ignore_cache: boolean }
  | { type: "request_full_frame"; buffer_id: number; runtime_gen: number }
  | { type: "frame_consumed"; buffer_id: number; runtime_gen: number; seq: number }
  | { type: "resize_viewport"; buffer_id: number; runtime_gen: number; viewport: ViewportSpec }
  | {
      type: "set_painting";
      buffer_id: number;
      runtime_gen: number;
      enabled: boolean;
      allow_partial?: boolean;
    }
  | { type: "send_input"; buffer_id: number; runtime_gen: number; input: EngineInputEvent }
  | { type: "insert_text"; buffer_id: number; runtime_gen: number; text: string }
  | { type: "query_hints"; req_id: number; buffer_id: number; runtime_gen: number; chars: string }
  | { type: "filter_hints"; buffer_id: number; runtime_gen: number; matching_hint_ids: number[] }
  | { type: "clear_hints"; buffer_id: number; runtime_gen: number }
  | { type: "click_hint"; buffer_id: number; runtime_gen: number; hint_id: number; new_tab: boolean }
  | { type: "query_headings"; req_id: number; buffer_id: number; runtime_gen: number }
  | { type: "query_selection"; req_id: number; buffer_id: number; runtime_gen: number }
  | { type: "scroll_to_y"; buffer_id: number; runtime_gen: number; y_px: number }
  | { type: "scroll_by"; buffer_id: number; runtime_gen: number; dx: number; dy: number }
  | { type: "extract_reader"; req_id: number; buffer_id: number; runtime_gen: number }
  | { type: "set_zoom"; buffer_id: number; runtime_gen: number; factor: number }
  | {
      type: "find_in_page";
      buffer_id: number;
      runtime_gen: number;
      text: string;
      forward: boolean;
      match_case: boolean;
      find_next: boolean;
      stop: boolean;
    }
  | { type: "execute_script"; req_id: number; buffer_id: number; runtime_gen: number; js: string }
  | { type: "insert_css"; req_id: number; buffer_id: number; runtime_gen: number; css: string }
  | { type: "remove_css"; req_id: number; buffer_id: number; runtime_gen: number; css_key: string }
  | { type: "set_partition_proxy"; req_id: number; partition: string; config: ProxyConfig }
  | { type: "set_no_script"; buffer_id: number; runtime_gen: number; enabled: boolean }
  | { type: "update_blocker_rules"; rules: string[] }
  | { type: "set_blocker_enabled"; buffer_id: number; runtime_gen: number; enabled: boolean }
  | { type: "respond_permission"; req_id: number; allow: boolean; remember: boolean }
  | { type: "respond_dialog"; req_id: number; accept: boolean; prompt_text: string | null }
  | { type: "respond_file_chooser"; req_id: number; files: string[] }
  | { type: "list_devtools_targets"; req_id: number }
  | { type: "query_sleep_readiness"; req_id: number; buffer_id: number; runtime_gen: number }
  | { type: "shutdown" };

export type EngineEvent =
  | { type: "document_policy_requested"; req_id: number; url: string }
  | { type: "engine_ready"; pid: number; debug_port: number; gpu_osr: boolean; display_scale: number }
  | {
      type: "command_response";
      req_id: number;
      ok: boolean;
      payload: unknown;
      error: string | null;
    }
  | {
      type: "frame_ready";
      buffer_id: number;
      runtime_gen: number;
      shm_name: string;
      byte_len: number;
      width_px: number;
      height_px: number;
      seq: number;
      dirty_rect: { x: number; y: number; width: number; height: number } | null;
    }
  | {
      type: "navigation_committed";
      buffer_id: number;
      runtime_gen: number;
      url: string;
      is_in_page: boolean;
    }
  | {
      type: "load_state_changed";
      buffer_id: number;
      runtime_gen: number;
      loading: boolean;
      progress: number;
      error: string | null;
    }
  | { type: "title_updated"; buffer_id: number; runtime_gen: number; title: string }
  | { type: "cursor_changed"; buffer_id: number; runtime_gen: number; cursor: string }
  | {
      type: "context_menu_requested";
      buffer_id: number;
      runtime_gen: number;
      link_url: string;
      selection: string;
      editable: boolean;
    }
  | {
      type: "open_popup_requested";
      popup_id?: number;
      parent_buffer_id: number;
      runtime_gen: number;
      url: string;
      disposition: string;
      partition: string;
    }
  | {
      type: "editable_focus_changed";
      buffer_id: number;
      runtime_gen: number;
      is_editable: boolean;
      tag: string;
    }
  | {
      type: "permission_requested";
      req_id: number;
      buffer_id: number;
      runtime_gen: number;
      origin: string;
      embedder: string;
      permission: string;
    }
  | {
      type: "dialog_requested";
      req_id: number;
      buffer_id: number;
      runtime_gen: number;
      kind: "alert" | "confirm" | "prompt" | "before_unload";
      message: string;
      default_text: string | null;
    }
  | {
      type: "file_chooser_requested";
      req_id: number;
      buffer_id: number;
      runtime_gen: number;
      multiple: boolean;
      accept: string[];
    }
  | {
      type: "download_started";
      retry_of?: string;
      download_id: string;
      buffer_id: number;
      url: string;
      filename: string;
      total_bytes: number | null;
      save_path: string;
    }
  | {
      type: "download_progress";
      download_id: string;
      received_bytes: number;
      total_bytes: number | null;
      state: "in_progress" | "completed" | "cancelled" | "interrupted";
    }
  | {
      type: "find_result";
      buffer_id: number;
      runtime_gen: number;
      active_match: number;
      total_matches: number;
      final_update: boolean;
    }
  | {
      type: "runtime_crashed";
      buffer_id: number;
      runtime_gen: number;
      reason: string;
      exit_code: number;
    }
  | { type: "popup_closed"; buffer_id: number; runtime_gen: number }
  | { type: "runtime_destroyed"; buffer_id: number; runtime_gen: number };

export function emitEvent(event: EngineEvent): void {
  process.stdout.write(`${JSON.stringify(event)}\n`);
}

export function startRequestLoop(
  onRequest: (req: EngineRequest) => Promise<void> | void,
  onClose?: () => void
): void {
  const rl = readline.createInterface({
    input: process.stdin,
    crlfDelay: Infinity,
  });

  rl.on("line", (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    try {
      const req = JSON.parse(trimmed) as EngineRequest;
      void Promise.resolve(onRequest(req)).catch((err) => {
        process.stderr.write(`[sunami-engine] request error: ${String(err)}\n`);
      });
    } catch (err) {
      process.stderr.write(`[sunami-engine] invalid IPC JSON: ${String(err)}\n`);
    }
  });

  rl.on("close", () => {
    onClose?.();
  });
}
