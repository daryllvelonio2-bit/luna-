//! Embedded QuickJS plugin runtime (`rquickjs`) exposing the DeepSeek/Cordis-style `ctx` API.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::{
    Context as JsContext, Error as JsError, Function, Module, Object as JsObject,
    Runtime as JsRuntime,
};
use tokio::sync::{mpsc, oneshot};

use crate::compiler::compile_typescript;
use crate::manifest::{
    PluginAgentEntry, PluginCommandSpec, PluginManifest, PluginScheduleDecl, PluginUiPanel,
    PluginWidget,
};
use crate::storage::{load_settings, save_settings, PluginStorage};

/// How long one plugin call may run before QuickJS is interrupted.
///
/// Every plugin shares one actor thread: a plugin that never returns from `while (true) {}` would
/// wedge that thread, and every later tool, command and event call would queue behind it forever.
/// QuickJS polls the interrupt handler while it executes, so a wall-clock deadline stops the call
/// and leaves the actor able to serve the next one.
/// How long a plugin's `apply(ctx)` and module evaluation may run during startup.
///
/// Longer than a call: a plugin legitimately reads files and seeds data here. It is still bounded,
/// because `PluginRuntimeHandle::spawn` waits on the actor's handshake: a plugin whose top-level
/// code never returns would otherwise hang the caller, not just itself.
const PLUGIN_STARTUP_TIMEOUT_MS: u64 = 15_000;

const PLUGIN_CALL_TIMEOUT_MS: u64 = 5_000;

/// Cap on native-call output a plugin can pull into the actor thread's memory.
const PLUGIN_NATIVE_MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// Run a child process with the call deadline: poll, kill on expiry, cap captured output.
/// The JS interrupt deadline cannot stop a blocking native call, so this is the bound that
/// keeps one `sleep 9999` from wedging every plugin on the shared actor thread.
fn run_process_bounded(
    cmd: &str,
    args: &[String],
    cwd: &str,
) -> Result<(i32, Vec<u8>, Vec<u8>), String> {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    // Plugin helpers run inside the detached `luna web` daemon (no console);
    // suppress a visible console window on Windows.
    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(cmd);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    if !cwd.trim().is_empty() {
        command.current_dir(cwd);
    }
    // Lead its own process group: on expiry the whole tree is killed, not just the direct
    // child. A grandchild inheriting the output pipe (`sh -c 'sleep 9999'`) otherwise keeps
    // the pipe open after the shell dies and wedges the shared actor thread forever.
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let child_pid = child.id();
    // Readers forward chunks over a channel (capped at the same byte budget) instead of
    // returning one buffer at thread end: the caller collects with a timeout, so a pipe
    // still held open after the group kill can never block it indefinitely.
    fn spawn_reader_for<R: Read + Send + 'static>(
        mut pipe: Option<R>,
    ) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut sent = 0usize;
            let mut chunk = [0u8; 8192];
            if let Some(pipe) = pipe.as_mut() {
                while let Ok(n) = pipe.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    if sent < PLUGIN_NATIVE_MAX_OUTPUT_BYTES {
                        let take = (PLUGIN_NATIVE_MAX_OUTPUT_BYTES - sent).min(n);
                        sent += take;
                        if tx.send(chunk[..take].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        rx
    }
    let out_rx = spawn_reader_for(child.stdout.take());
    let err_rx = spawn_reader_for(child.stderr.take());
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_millis(PLUGIN_CALL_TIMEOUT_MS);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(None) => {
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(child_pid as i32), libc::SIGKILL);
                }
                #[cfg(windows)]
                {
                    let _ = Command::new("taskkill")
                        .args(["/T", "/F", "/PID", &child_pid.to_string()])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .creation_flags(CREATE_NO_WINDOW)
                        .status();
                }
                let _ = child.kill();
                break child.wait().ok();
            }
            Err(_) => break None,
        }
    };
    let _ = child.wait();
    fn collect(rx: std::sync::mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
        let mut buf = Vec::new();
        let grace = std::time::Instant::now() + std::time::Duration::from_millis(500);
        loop {
            let now = std::time::Instant::now();
            if now >= grace {
                break;
            }
            match rx.recv_timeout(grace - now) {
                Ok(chunk) => buf.extend_from_slice(&chunk),
                Err(_) => break,
            }
        }
        buf
    }
    let stdout = collect(out_rx);
    let stderr = collect(err_rx);
    match status {
        Some(s) => Ok((s.code().unwrap_or(-1), stdout, stderr)),
        None => Err("process did not exit producing a status".to_string()),
    }
}

fn now_millis() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    u64::try_from(
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

/// Install the deadline QuickJS polls during execution. Zero means no call is in progress.
fn install_call_deadline(runtime: &JsRuntime) -> Arc<std::sync::atomic::AtomicU64> {
    let deadline = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let watched = deadline.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        let limit = watched.load(std::sync::atomic::Ordering::Relaxed);
        limit != 0 && now_millis() >= limit
    })));
    deadline
}

/// Run one plugin call under the deadline.
fn with_call_deadline<T>(
    deadline: &std::sync::atomic::AtomicU64,
    budget_ms: u64,
    call: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let limit = now_millis().saturating_add(budget_ms);
    deadline.store(limit, std::sync::atomic::Ordering::Relaxed);
    let outcome = call();
    deadline.store(0, std::sync::atomic::Ordering::Relaxed);
    // An interruption surfaces as an ordinary JS exception, so report the deadline itself when it
    // is what stopped the call.
    match outcome {
        Err(error) if now_millis() >= limit => Err(format!(
            "plugin call exceeded {budget_ms}ms and was interrupted: {error}"
        )),
        other => other,
    }
}

/// Invoke one `globals`-level plugin function under the call deadline, draining any jobs it queued.
fn invoke_plugin_fn(
    runtime: &JsRuntime,
    context: &JsContext,
    global: &str,
    arg_a: &str,
    arg_b: &str,
    deadline: &std::sync::atomic::AtomicU64,
) -> Result<String, String> {
    with_call_deadline(deadline, PLUGIN_CALL_TIMEOUT_MS, || {
        let start = context.with(|ctx| -> Result<(), String> {
            let invoker: Function = ctx.globals().get(global).map_err(|e| e.to_string())?;
            invoker
                .call::<_, ()>((arg_a, arg_b))
                .map_err(|e| e.to_string())
        });
        match start.and_then(|()| drain_pending_jobs(runtime)) {
            Ok(()) => context.with(|ctx| take_async_result(&ctx)),
            Err(e) => Err(e),
        }
    })
}

/// Tool metadata registered by a plugin via `ctx.tools.register(...)`.
#[derive(Debug, Clone)]
pub struct RegisteredPluginTool {
    pub plugin_id: String,
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
    pub is_mutating: bool,
}

/// Snapshot of everything a plugin registered during `apply(ctx)`.
#[derive(Debug, Clone, Default)]
pub struct PluginRegistrations {
    pub tools: Vec<RegisteredPluginTool>,
    pub agents: Vec<PluginAgentEntry>,
    pub commands: Vec<PluginCommandSpec>,
    pub schedules: Vec<PluginScheduleDecl>,
    pub panels: Vec<PluginUiPanel>,
}

enum ActorCmd {
    CallTool {
        name: String,
        args_json: String,
        reply: oneshot::Sender<Result<String, String>>,
    },
    CallCommand {
        name: String,
        args_json: String,
        reply: oneshot::Sender<Result<String, String>>,
    },
    EmitEvent {
        event: String,
        payload_json: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Dispose {
        reply: oneshot::Sender<()>,
    },
}

/// Handle to a running plugin QuickJS actor thread.
pub struct PluginRuntimeHandle {
    pub plugin_id: String,
    pub registrations: PluginRegistrations,
    live_panels: Arc<Mutex<Vec<PluginUiPanel>>>,
    live_custom_html: Arc<Mutex<Option<String>>>,
    cmd_tx: mpsc::UnboundedSender<ActorCmd>,
    join_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl PluginRuntimeHandle {
    pub fn spawn(
        manifest: PluginManifest,
        plugin_dir: PathBuf,
        js_code: String,
    ) -> Result<Self, String> {
        Self::spawn_with_workspace(manifest, plugin_dir, None, js_code)
    }

    pub fn spawn_with_workspace(
        manifest: PluginManifest,
        plugin_dir: PathBuf,
        workspace_root: Option<PathBuf>,
        js_code: String,
    ) -> Result<Self, String> {
        let tokio_handle = tokio::runtime::Handle::try_current().ok();
        let (init_tx, init_rx) = std::sync::mpsc::channel::<
            Result<(PluginRegistrations, mpsc::UnboundedSender<ActorCmd>), String>,
        >();
        let live_panels = Arc::new(Mutex::new(Vec::new()));
        let live_custom_html = Arc::new(Mutex::new(None));
        let live_panels_clone = live_panels.clone();
        let live_custom_html_clone = live_custom_html.clone();

        let plugin_id = manifest.id.clone();
        let thread_name = format!("luna-plugin-{}", plugin_id);
        let handle = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                run_plugin_actor(
                    manifest,
                    plugin_dir,
                    workspace_root,
                    js_code,
                    tokio_handle,
                    live_panels_clone,
                    live_custom_html_clone,
                    init_tx,
                );
            })
            .map_err(|e| format!("failed to spawn plugin thread: {e}"))?;

        match init_rx.recv() {
            Ok(Ok((registrations, cmd_tx))) => Ok(Self {
                plugin_id,
                registrations,
                live_panels,
                live_custom_html,
                cmd_tx,
                join_handle: Mutex::new(Some(handle)),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(e) => {
                let _ = handle.join();
                Err(format!("plugin actor terminated during startup: {e}"))
            }
        }
    }

    pub fn live_panels(&self) -> Vec<PluginUiPanel> {
        self.live_panels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn live_custom_html(&self) -> Option<String> {
        self.live_custom_html
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub async fn call_tool(&self, name: &str, args: &serde_json::Value) -> Result<String, String> {
        let (tx, rx) = oneshot::channel();
        let args_json = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
        self.cmd_tx
            .send(ActorCmd::CallTool {
                name: name.to_string(),
                args_json,
                reply: tx,
            })
            .map_err(|_| format!("plugin '{}' is not running", self.plugin_id))?;
        rx.await
            .map_err(|_| format!("plugin '{}' dropped tool response", self.plugin_id))?
    }

    pub async fn call_command(
        &self,
        name: &str,
        args: &serde_json::Value,
    ) -> Result<String, String> {
        let (tx, rx) = oneshot::channel();
        let args_json = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
        self.cmd_tx
            .send(ActorCmd::CallCommand {
                name: name.to_string(),
                args_json,
                reply: tx,
            })
            .map_err(|_| format!("plugin '{}' is not running", self.plugin_id))?;
        rx.await
            .map_err(|_| format!("plugin '{}' dropped command response", self.plugin_id))?
    }

    pub async fn emit_event(&self, event: &str, payload: &serde_json::Value) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        let payload_json = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
        self.cmd_tx
            .send(ActorCmd::EmitEvent {
                event: event.to_string(),
                payload_json,
                reply: tx,
            })
            .map_err(|_| format!("plugin '{}' is not running", self.plugin_id))?;
        rx.await
            .map_err(|_| format!("plugin '{}' dropped event response", self.plugin_id))?
    }

    pub fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        let _ = self.cmd_tx.send(ActorCmd::Dispose { reply: tx });
        if tokio::runtime::Handle::try_current().is_err() {
            let _ = rx.blocking_recv();
            if let Ok(mut guard) = self.join_handle.lock() {
                if let Some(h) = guard.take() {
                    let _ = h.join();
                }
            }
        } else if let Ok(mut guard) = self.join_handle.lock() {
            if let Some(h) = guard.take() {
                std::thread::spawn(move || {
                    let _ = h.join();
                });
            }
        }
    }
}

impl Drop for PluginRuntimeHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

const SDK_PRELUDE: &str = r#"
globalThis.__luna_state = {
  tools: Object.create(null),
  commands: Object.create(null),
  events: Object.create(null),
  disposers: []
};

(function installWebGlobals() {
  const fmtArgs = (args) =>
    Array.from(args)
      .map((a) => {
        if (typeof a === 'string') return a;
        try { return JSON.stringify(a); } catch (_) { return String(a); }
      })
      .join(' ');
  globalThis.console = {
    log: function() { __luna_host.log('info', fmtArgs(arguments)); },
    info: function() { __luna_host.log('info', fmtArgs(arguments)); },
    debug: function() { __luna_host.log('info', fmtArgs(arguments)); },
    warn: function() { __luna_host.log('warn', fmtArgs(arguments)); },
    error: function() { __luna_host.log('error', fmtArgs(arguments)); },
  };
  globalThis.fetch = function(url, options) {
    return new Promise(function(resolve, reject) {
      try {
        const res = JSON.parse(__luna_host.netFetch(String(url), JSON.stringify(options || {})));
        if (res.error && !res.status) {
          reject(new Error(String(res.error)));
          return;
        }
        const bodyText = String(res.body || '');
        resolve({
          ok: Boolean(res.ok),
          status: Number(res.status || 0),
          statusText: res.ok ? 'OK' : 'Error',
          url: String(url),
          text: function() { return Promise.resolve(bodyText); },
          json: function() {
            try { return Promise.resolve(JSON.parse(bodyText)); }
            catch (e) { return Promise.reject(e); }
          }
        });
      } catch (err) {
        reject(err);
      }
    });
  };
})();

globalThis.__luna_create_ctx = function(pluginId) {
  const manifestObj = JSON.parse(__luna_host.manifestJson());
  return {
    pluginId: pluginId,
    pluginDir: __luna_host.pluginDir(),
    manifest: manifestObj,
    workspace: {
      root: __luna_host.workspaceRoot()
    },
    env: {
      get: function(key) {
        const val = __luna_host.envGet(String(key));
        return val === null ? undefined : val;
      }
    },
    tools: {
      register: function(def, handler) {
        if (!def || !def.name) throw new Error('tool definition requires a name');
        globalThis.__luna_state.tools[def.name] = handler;
        __luna_host.registerTool(JSON.stringify({
          name: String(def.name),
          description: String(def.description || ''),
          parameters: def.parameters || { type: 'object', properties: {} },
          mutating: def.mutating === undefined ? true : Boolean(def.mutating) // fail closed: omitted mutating means the approval gate applies
        }));
      }
    },
    agents: {
      register: function(def) {
        if (!def || !def.name) throw new Error('agent definition requires a name');
        __luna_host.registerAgent(JSON.stringify(def));
      }
    },
    commands: {
      register: function(name, descOrFn, maybeFn) {
        const description = typeof descOrFn === 'string' ? descOrFn : '';
        const handler = typeof descOrFn === 'function' ? descOrFn : maybeFn;
        globalThis.__luna_state.commands[name] = handler;
        __luna_host.registerCommand(JSON.stringify({ name: String(name), description: String(description) }));
      }
    },
    schedules: {
      register: function(def) {
        if (!def || !def.name || !def.rule || !def.instruction) {
          throw new Error('schedule requires name, rule, and instruction');
        }
        __luna_host.registerSchedule(JSON.stringify(def));
      }
    },
    events: {
      on: function(eventName, handler) {
        if (!globalThis.__luna_state.events[eventName]) {
          globalThis.__luna_state.events[eventName] = [];
        }
        globalThis.__luna_state.events[eventName].push(handler);
      },
      emit: function(eventName, payload) {
        const list = globalThis.__luna_state.events[eventName] || [];
        for (const fn of list) {
          fn(payload);
        }
      }
    },
    fs: {
      readText: function(path) { return __luna_host.fsReadText(String(path)); },
      writeText: function(path, text) { return __luna_host.fsWriteText(String(path), String(text)); },
      exists: function(path) { return __luna_host.fsExists(String(path)); },
      listDir: function(path) { return JSON.parse(__luna_host.fsListDir(String(path))); },
      remove: function(path) { return __luna_host.fsRemove(String(path)); }
    },
    process: {
      exec: function(cmd, args, cwd) {
        const res = __luna_host.processExec(String(cmd), JSON.stringify(args || []), cwd ? String(cwd) : '');
        return JSON.parse(res);
      }
    },
    net: {
      fetch: function(url, options) {
        const res = __luna_host.netFetch(String(url), JSON.stringify(options || {}));
        return JSON.parse(res);
      }
    },
    storage: {
      get: function(key) {
        const raw = __luna_host.storageGet(String(key));
        return raw === '' ? null : JSON.parse(raw);
      },
      set: function(key, val) {
        __luna_host.storageSet(String(key), JSON.stringify(val === undefined ? null : val));
      },
      delete: function(key) { return __luna_host.storageDelete(String(key)); },
      list: function() { return JSON.parse(__luna_host.storageList()); },
      entries: function() {
        const keys = JSON.parse(__luna_host.storageList());
        const out = {};
        for (const k of keys) {
          const raw = __luna_host.storageGet(String(k));
          out[k] = raw === '' ? null : JSON.parse(raw);
        }
        return out;
      },
      clear: function() {
        const keys = JSON.parse(__luna_host.storageList());
        for (const k of keys) {
          __luna_host.storageDelete(String(k));
        }
      }
    },
    settings: {
      all: function() { return JSON.parse(__luna_host.settingsAll()); },
      get: function(key, defaultValue) {
        const all = JSON.parse(__luna_host.settingsAll());
        if (!key) return all;
        return Object.prototype.hasOwnProperty.call(all, key) ? all[key] : defaultValue;
      },
      set: function(key, val) {
        __luna_host.settingsSet(String(key), JSON.stringify(val === undefined ? null : val));
      }
    },
    ui: {
      registerPanel: function(panel) {
        __luna_host.registerPanel(JSON.stringify(panel));
      },
      updatePanel: function(panelId, patch) {
        __luna_host.updatePanel(String(panelId || ''), JSON.stringify(patch || {}));
      },
      removePanel: function(panelId) {
        __luna_host.removePanel(String(panelId || ''));
      },
      getPanels: function() {
        return JSON.parse(__luna_host.getPanels());
      },
      setCustomHtml: function(html) {
        __luna_host.setCustomHtml(html === null || html === undefined ? '' : String(html));
      },
      notify: function(message, kind) {
        __luna_host.log(kind === 'error' ? 'error' : 'info', '[notify] ' + String(message || ''));
      }
    },
    effect: function(disposer) {
      if (typeof disposer === 'function') {
        globalThis.__luna_state.disposers.push(disposer);
      }
    },
    log: function(level, msg) {
      __luna_host.log(String(level || 'info'), String(msg || ''));
    }
  };
};

globalThis.__luna_async_state = { done: true, ok: true, value: '' };

globalThis.__luna_track_promise = function(factory) {
  globalThis.__luna_async_state = { done: false, ok: false, value: '' };
  let p;
  try {
    p = Promise.resolve(factory());
  } catch (e) {
    globalThis.__luna_async_state = { done: true, ok: false, value: e && e.stack ? String(e.stack) : String(e) };
    return;
  }
  p.then(
    function(out) {
      const str = typeof out === 'string' ? out : JSON.stringify(out === undefined ? null : out);
      globalThis.__luna_async_state = { done: true, ok: true, value: str };
    },
    function(err) {
      const msg = err && err.stack ? String(err.stack) : String(err);
      globalThis.__luna_async_state = { done: true, ok: false, value: msg };
    }
  );
};

globalThis.__luna_start_apply = function(applyFn, pluginId) {
  const ctx = globalThis.__luna_create_ctx(pluginId);
  globalThis.__luna_track_promise(function() { return applyFn(ctx); });
};

globalThis.__luna_invoke_tool = function(name, argsJson) {
  globalThis.__luna_track_promise(function() {
    const fn = globalThis.__luna_state.tools[name];
    if (!fn) throw new Error('unknown plugin tool: ' + name);
    const args = argsJson ? JSON.parse(argsJson) : {};
    return fn(args);
  });
};

globalThis.__luna_invoke_command = function(name, argsJson) {
  globalThis.__luna_track_promise(function() {
    const fn = globalThis.__luna_state.commands[name];
    if (!fn) throw new Error('unknown plugin command: ' + name);
    const args = argsJson ? JSON.parse(argsJson) : {};
    return fn(args);
  });
};

globalThis.__luna_dispatch_event = function(eventName, payloadJson) {
  globalThis.__luna_track_promise(function() {
    const list = globalThis.__luna_state.events[eventName] || [];
    const payload = payloadJson ? JSON.parse(payloadJson) : {};
    const tasks = [];
    for (const fn of list) {
      tasks.push(Promise.resolve(fn(payload)));
    }
    return Promise.all(tasks).then(function() { return 'ok'; });
  });
};

globalThis.__luna_dispose_all = function() {
  for (const fn of globalThis.__luna_state.disposers) {
    try { fn(); } catch (_) {}
  }
  globalThis.__luna_state.disposers = [];
};
"#;

struct PluginModuleResolver {
    plugin_dir: PathBuf,
}

impl Resolver for PluginModuleResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &rquickjs::Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if name == "@luna/sdk" {
            return Ok("@luna/sdk".to_string());
        }
        if !name.starts_with('.') {
            return Err(JsError::new_resolving(base, name));
        }
        let base_path = Path::new(base);
        let base_dir = if base_path.is_absolute() {
            base_path.parent().unwrap_or(&self.plugin_dir).to_path_buf()
        } else {
            // Entry module name is plugin_id; resolve relative imports from `src/` or plugin root.
            let src_dir = self.plugin_dir.join("src");
            if src_dir.is_dir() {
                src_dir
            } else {
                self.plugin_dir.clone()
            }
        };
        let raw_candidate = base_dir.join(name);
        let candidates = [
            raw_candidate.clone(),
            raw_candidate.with_extension("ts"),
            raw_candidate.with_extension("tsx"),
            raw_candidate.with_extension("js"),
            raw_candidate.with_extension("mjs"),
            raw_candidate.with_extension("json"),
            raw_candidate.join("index.ts"),
            raw_candidate.join("index.js"),
        ];
        let root_canon = self
            .plugin_dir
            .canonicalize()
            .unwrap_or_else(|_| self.plugin_dir.clone());
        for cand in candidates {
            if cand.is_file() {
                if let Ok(canon) = cand.canonicalize() {
                    if canon.starts_with(&root_canon) {
                        return Ok(canon.to_string_lossy().into_owned());
                    }
                }
            }
        }
        Err(JsError::new_resolving(base, name))
    }
}

struct PluginModuleLoader;

impl Loader for PluginModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &rquickjs::Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js>> {
        if name == "@luna/sdk" {
            return Module::declare(
                ctx.clone(),
                name,
                "export const SDK_VERSION = '0.1.17';\nexport default { SDK_VERSION };",
            );
        }
        let path = Path::new(name);
        let raw = std::fs::read_to_string(path).map_err(|_| JsError::new_loading(name))?;
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let js = if ext == "ts" || ext == "tsx" {
            compile_typescript(name, &raw).map_err(|_| JsError::new_loading(name))?
        } else if ext == "json" {
            format!("export default {raw};")
        } else {
            raw
        };
        Module::declare(ctx.clone(), name, js)
    }
}

fn drain_pending_jobs(runtime: &JsRuntime) -> Result<(), String> {
    while runtime.is_job_pending() {
        runtime
            .execute_pending_job()
            .map_err(|err| format!("pending async job failed: {err:?}"))?;
    }
    Ok(())
}

fn take_async_result<'js>(ctx: &rquickjs::Ctx<'js>) -> Result<String, String> {
    let state: JsObject<'js> = ctx
        .globals()
        .get("__luna_async_state")
        .map_err(|e| format!("missing async state: {e}"))?;
    let done: bool = state.get("done").unwrap_or(false);
    if !done {
        return Err("plugin async handler did not settle".to_string());
    }
    let ok: bool = state.get("ok").unwrap_or(false);
    let val: String = state.get("value").unwrap_or_default();
    if ok {
        Ok(val)
    } else {
        Err(val)
    }
}

#[allow(clippy::too_many_arguments)]
fn run_plugin_actor(
    manifest: PluginManifest,
    plugin_dir: PathBuf,
    workspace_root: Option<PathBuf>,
    js_code: String,
    tokio_handle: Option<tokio::runtime::Handle>,
    live_panels: Arc<Mutex<Vec<PluginUiPanel>>>,
    live_custom_html: Arc<Mutex<Option<String>>>,
    init_tx: std::sync::mpsc::Sender<
        Result<(PluginRegistrations, mpsc::UnboundedSender<ActorCmd>), String>,
    >,
) {
    let runtime = match JsRuntime::new() {
        Ok(rt) => rt,
        Err(e) => {
            let _ = init_tx.send(Err(format!("QuickJS runtime init failed: {e}")));
            return;
        }
    };
    runtime.set_loader(
        PluginModuleResolver {
            plugin_dir: plugin_dir.clone(),
        },
        PluginModuleLoader,
    );
    let call_deadline = install_call_deadline(&runtime);
    let context = match JsContext::full(&runtime) {
        Ok(ctx) => ctx,
        Err(e) => {
            let _ = init_tx.send(Err(format!("QuickJS context init failed: {e}")));
            return;
        }
    };

    let registrations = Arc::new(Mutex::new(PluginRegistrations::default()));
    let storage = match PluginStorage::open(&plugin_dir.join("data.db")) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            let _ = init_tx.send(Err(format!("plugin storage init failed: {e}")));
            return;
        }
    };

    let startup_res = with_call_deadline(&call_deadline, PLUGIN_STARTUP_TIMEOUT_MS, || {
        context.with(|ctx| -> Result<(), String> {
            install_host_bindings(
                &ctx,
                &manifest,
                &plugin_dir,
                workspace_root.as_deref(),
                registrations.clone(),
                live_panels.clone(),
                live_custom_html.clone(),
                storage.clone(),
                tokio_handle.clone(),
            )
            .map_err(|e| format!("failed to install host bindings: {e}"))?;

            ctx.eval::<(), _>(SDK_PRELUDE)
                .map_err(|e| format!("SDK prelude failed: {e}"))?;

            let module = Module::declare(ctx.clone(), manifest.id.as_str(), js_code)
                .map_err(|e| format!("plugin module parse error: {e}"))?;
            let (evaluated, promise) = module
                .eval()
                .map_err(|e| format!("plugin module eval error: {e}"))?;
            let _ = promise;

            if let Ok(apply_fn) = evaluated.get::<_, Function>("apply") {
                let start_apply: Function = ctx
                    .globals()
                    .get("__luna_start_apply")
                    .map_err(|e| format!("missing apply starter: {e}"))?;
                start_apply
                    .call::<_, ()>((apply_fn, manifest.id.as_str()))
                    .map_err(|e| format!("plugin apply(ctx) threw: {e}"))?;
            }

            Ok(())
        })
    });

    if let Err(err) = startup_res {
        let _ = init_tx.send(Err(err));
        return;
    }

    // The async half of `apply(ctx)` is startup too: an unhandled promise that never settles must
    // fail the plugin rather than block the handshake the caller is waiting on.
    let settled = with_call_deadline(&call_deadline, PLUGIN_STARTUP_TIMEOUT_MS, || {
        drain_pending_jobs(&runtime)?;
        context.with(|ctx| take_async_result(&ctx))
    });
    if let Err(err) = settled {
        let _ = init_tx.send(Err(format!("plugin apply(ctx) failed: {err}")));
        return;
    }

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ActorCmd>();
    let regs_snapshot = registrations
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if init_tx.send(Ok((regs_snapshot, cmd_tx))).is_err() {
        return;
    }

    while let Some(cmd) = cmd_rx.blocking_recv() {
        match cmd {
            ActorCmd::CallTool {
                name,
                args_json,
                reply,
            } => {
                let res = invoke_plugin_fn(
                    &runtime,
                    &context,
                    "__luna_invoke_tool",
                    &name,
                    &args_json,
                    &call_deadline,
                );
                let _ = reply.send(res);
            }
            ActorCmd::CallCommand {
                name,
                args_json,
                reply,
            } => {
                let res = invoke_plugin_fn(
                    &runtime,
                    &context,
                    "__luna_invoke_command",
                    &name,
                    &args_json,
                    &call_deadline,
                );
                let _ = reply.send(res);
            }
            ActorCmd::EmitEvent {
                event,
                payload_json,
                reply,
            } => {
                let res = invoke_plugin_fn(
                    &runtime,
                    &context,
                    "__luna_dispatch_event",
                    &event,
                    &payload_json,
                    &call_deadline,
                );
                let _ = reply.send(res.map(|_| ()));
            }
            ActorCmd::Dispose { reply } => {
                // Also bounded: a plugin whose disposer hangs must not keep the actor thread —
                // and every handle that joins it — alive forever.
                let _ = with_call_deadline(&call_deadline, PLUGIN_CALL_TIMEOUT_MS, || {
                    context.with(|ctx| {
                        if let Ok(disposer) = ctx.globals().get::<_, Function>("__luna_dispose_all")
                        {
                            let _ = disposer.call::<_, ()>(());
                        }
                    });
                    Ok(())
                });
                let _ = reply.send(());
                break;
            }
        }
    }
}

fn parse_widgets_tolerant(val: &serde_json::Value) -> Vec<PluginWidget> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| serde_json::from_value::<PluginWidget>(item.clone()).ok())
        .collect()
}

fn upsert_panel(panels: &mut Vec<PluginUiPanel>, panel: PluginUiPanel) {
    if let Some(existing) = panels.iter_mut().find(|p| p.id == panel.id) {
        *existing = panel;
    } else {
        panels.push(panel);
    }
}

#[allow(clippy::too_many_arguments)]
fn install_host_bindings<'js>(
    ctx: &rquickjs::Ctx<'js>,
    manifest: &PluginManifest,
    plugin_dir: &Path,
    workspace_root: Option<&Path>,
    regs: Arc<Mutex<PluginRegistrations>>,
    live_panels: Arc<Mutex<Vec<PluginUiPanel>>>,
    live_custom_html: Arc<Mutex<Option<String>>>,
    storage: Arc<PluginStorage>,
    tokio_handle: Option<tokio::runtime::Handle>,
) -> rquickjs::Result<()> {
    let plugin_id = manifest.id.as_str();
    let host = rquickjs::Object::new(ctx.clone())?;

    // Metadata bindings (manifest, pluginDir, workspaceRoot, envGet)
    {
        let m_json = serde_json::json!({
            "id": manifest.id,
            "name": manifest.name,
            "version": manifest.version,
            "description": manifest.description,
        })
        .to_string();
        host.set(
            "manifestJson",
            Function::new(ctx.clone(), move || -> String { m_json.clone() })?,
        )?;
        let p_dir = plugin_dir.display().to_string();
        host.set(
            "pluginDir",
            Function::new(ctx.clone(), move || -> String { p_dir.clone() })?,
        )?;
        let ws_root = workspace_root
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        host.set(
            "workspaceRoot",
            Function::new(ctx.clone(), move || -> String { ws_root.clone() })?,
        )?;
        host.set(
            "envGet",
            Function::new(ctx.clone(), |key: String| -> Option<String> {
                std::env::var(key).ok()
            })?,
        )?;
    }

    // registerTool
    {
        let pid = plugin_id.to_string();
        let regs = regs.clone();
        host.set(
            "registerTool",
            Function::new(
                ctx.clone(),
                move |json_str: String| -> rquickjs::Result<()> {
                    let val: serde_json::Value =
                        serde_json::from_str(&json_str).unwrap_or_default();
                    let name = val
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let description = val
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let parameters = val
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));
                    let is_mutating = val
                        .get("mutating")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if !name.is_empty() {
                        regs.lock().unwrap_or_else(|e| e.into_inner()).tools.push(
                            RegisteredPluginTool {
                                plugin_id: pid.clone(),
                                name,
                                description,
                                parameters,
                                is_mutating,
                            },
                        );
                    }
                    Ok(())
                },
            )?,
        )?;
    }

    // registerAgent
    {
        let pid = plugin_id.to_string();
        let regs = regs.clone();
        host.set(
            "registerAgent",
            Function::new(
                ctx.clone(),
                move |json_str: String| -> rquickjs::Result<()> {
                    let val: serde_json::Value =
                        serde_json::from_str(&json_str).unwrap_or_default();
                    let id = val
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&pid)
                        .to_string();
                    let name = val
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&pid)
                        .to_string();
                    let description = val
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let icon = val
                        .get("icon")
                        .and_then(|v| v.as_str())
                        .unwrap_or("puzzle")
                        .to_string();
                    let system_prompt = val
                        .get("systemPrompt")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let model = val
                        .get("model")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    let registered_tools = val
                        .get("tools")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let panel_ids = val
                        .get("panelId")
                        .and_then(|v| v.as_str())
                        .map(|s| vec![s.to_string()])
                        .unwrap_or_default();

                    regs.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .agents
                        .push(PluginAgentEntry {
                            plugin_id: pid.clone(),
                            id,
                            name,
                            description,
                            icon,
                            system_prompt,
                            model,
                            registered_tools,
                            panel_ids,
                        });
                    Ok(())
                },
            )?,
        )?;
    }

    // registerCommand
    {
        let pid = plugin_id.to_string();
        let regs = regs.clone();
        host.set(
            "registerCommand",
            Function::new(
                ctx.clone(),
                move |json_str: String| -> rquickjs::Result<()> {
                    let val: serde_json::Value =
                        serde_json::from_str(&json_str).unwrap_or_default();
                    let name = val
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let description = val
                        .get("description")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    if !name.is_empty() {
                        regs.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .commands
                            .push(PluginCommandSpec {
                                plugin_id: pid.clone(),
                                name,
                                description,
                            });
                    }
                    Ok(())
                },
            )?,
        )?;
    }

    // registerSchedule
    {
        let pid = plugin_id.to_string();
        let regs = regs.clone();
        host.set(
            "registerSchedule",
            Function::new(
                ctx.clone(),
                move |json_str: String| -> rquickjs::Result<()> {
                    let val: serde_json::Value =
                        serde_json::from_str(&json_str).unwrap_or_default();
                    let id = val
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("{}-{}", pid, uuid::Uuid::new_v4().simple()));
                    let name = val
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let rule = val
                        .get("rule")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let instruction = val
                        .get("instruction")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let delivery_mode = val
                        .get("target")
                        .and_then(|v| v.as_str())
                        .unwrap_or("new_session_each_run")
                        .to_string();
                    regs.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .schedules
                        .push(PluginScheduleDecl {
                            plugin_id: pid.clone(),
                            id,
                            name,
                            rule,
                            instruction,
                            delivery_mode,
                        });
                    Ok(())
                },
            )?,
        )?;
    }

    // registerPanel
    {
        let pid = plugin_id.to_string();
        let regs = regs.clone();
        let live_panels = live_panels.clone();
        host.set(
            "registerPanel",
            Function::new(
                ctx.clone(),
                move |json_str: String| -> rquickjs::Result<()> {
                    let val: serde_json::Value =
                        serde_json::from_str(&json_str).unwrap_or_default();
                    let id = val
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("panel")
                        .to_string();
                    let title = val
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Panel")
                        .to_string();
                    let icon = val.get("icon").and_then(|v| v.as_str()).map(str::to_string);
                    let widgets = val
                        .get("widgets")
                        .map(parse_widgets_tolerant)
                        .unwrap_or_default();
                    let panel = PluginUiPanel {
                        plugin_id: pid.clone(),
                        id,
                        title,
                        icon,
                        widgets,
                    };
                    upsert_panel(
                        &mut regs.lock().unwrap_or_else(|e| e.into_inner()).panels,
                        panel.clone(),
                    );
                    upsert_panel(
                        &mut live_panels.lock().unwrap_or_else(|e| e.into_inner()),
                        panel,
                    );
                    Ok(())
                },
            )?,
        )?;
    }

    // updatePanel
    {
        let pid = plugin_id.to_string();
        let live_panels = live_panels.clone();
        host.set(
            "updatePanel",
            Function::new(
                ctx.clone(),
                move |panel_id: String, json_str: String| -> rquickjs::Result<()> {
                    let val: serde_json::Value =
                        serde_json::from_str(&json_str).unwrap_or_default();
                    let target_id = if panel_id.trim().is_empty() {
                        val.get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("panel")
                            .to_string()
                    } else {
                        panel_id
                    };
                    let mut guard = live_panels.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(existing) = guard.iter_mut().find(|p| p.id == target_id) {
                        if let Some(t) = val.get("title").and_then(|v| v.as_str()) {
                            existing.title = t.to_string();
                        }
                        if let Some(ic) = val.get("icon").and_then(|v| v.as_str()) {
                            existing.icon = Some(ic.to_string());
                        }
                        if let Some(w) = val.get("widgets") {
                            existing.widgets = parse_widgets_tolerant(w);
                        }
                    } else {
                        let title = val
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Panel")
                            .to_string();
                        let icon = val.get("icon").and_then(|v| v.as_str()).map(str::to_string);
                        let widgets = val
                            .get("widgets")
                            .map(parse_widgets_tolerant)
                            .unwrap_or_default();
                        guard.push(PluginUiPanel {
                            plugin_id: pid.clone(),
                            id: target_id,
                            title,
                            icon,
                            widgets,
                        });
                    }
                    Ok(())
                },
            )?,
        )?;
    }

    // removePanel
    {
        let live_panels = live_panels.clone();
        host.set(
            "removePanel",
            Function::new(
                ctx.clone(),
                move |panel_id: String| -> rquickjs::Result<()> {
                    let mut guard = live_panels.lock().unwrap_or_else(|e| e.into_inner());
                    guard.retain(|p| p.id != panel_id);
                    Ok(())
                },
            )?,
        )?;
    }

    // getPanels
    {
        host.set(
            "getPanels",
            Function::new(ctx.clone(), move || -> String {
                let guard = live_panels.lock().unwrap_or_else(|e| e.into_inner());
                serde_json::to_string(&*guard).unwrap_or_else(|_| "[]".to_string())
            })?,
        )?;
    }

    // setCustomHtml
    {
        let custom_html = live_custom_html;
        host.set(
            "setCustomHtml",
            Function::new(ctx.clone(), move |html: String| -> rquickjs::Result<()> {
                let mut guard = custom_html.lock().unwrap_or_else(|e| e.into_inner());
                if html.trim().is_empty() {
                    *guard = None;
                } else {
                    *guard = Some(html);
                }
                Ok(())
            })?,
        )?;
    }

    // fs bindings (full local access per desktop-program model)
    host.set(
        "fsReadText",
        Function::new(ctx.clone(), |path: String| -> String {
            std::fs::read_to_string(&path).unwrap_or_else(|e| format!("ERR:{e}"))
        })?,
    )?;
    host.set(
        "fsWriteText",
        Function::new(ctx.clone(), |path: String, text: String| -> bool {
            if let Some(parent) = std::path::Path::new(&path).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&path, text).is_ok()
        })?,
    )?;
    host.set(
        "fsExists",
        Function::new(ctx.clone(), |path: String| -> bool {
            std::path::Path::new(&path).exists()
        })?,
    )?;
    host.set(
        "fsListDir",
        Function::new(ctx.clone(), |path: String| -> String {
            let entries: Vec<String> = std::fs::read_dir(&path)
                .ok()
                .map(|rd| {
                    rd.flatten()
                        .filter_map(|e| e.file_name().into_string().ok())
                        .collect()
                })
                .unwrap_or_default();
            serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string())
        })?,
    )?;
    host.set(
        "fsRemove",
        Function::new(ctx.clone(), |path: String| -> bool {
            let p = std::path::Path::new(&path);
            if p.is_dir() {
                std::fs::remove_dir_all(p).is_ok()
            } else {
                std::fs::remove_file(p).is_ok()
            }
        })?,
    )?;

    // processExec
    host.set(
        "processExec",
        Function::new(
            ctx.clone(),
            |cmd: String, args_json: String, cwd: String| -> String {
                let args: Vec<String> = serde_json::from_str(&args_json).unwrap_or_default();
                match run_process_bounded(&cmd, &args, &cwd) {
                    Ok((status, stdout, stderr)) => serde_json::json!({
                        "status": status,
                        "stdout": String::from_utf8_lossy(&stdout).to_string(),
                        "stderr": String::from_utf8_lossy(&stderr).to_string(),
                    })
                    .to_string(),
                    Err(e) => serde_json::json!({
                        "status": -1,
                        "stdout": "",
                        "stderr": e,
                    })
                    .to_string(),
                }
            },
        )?,
    )?;

    // netFetch
    {
        let rt_handle = tokio_handle;
        host.set(
            "netFetch",
            Function::new(
                ctx.clone(),
                move |url: String, opts_json: String| -> String {
                    let opts: serde_json::Value =
                        serde_json::from_str(&opts_json).unwrap_or_default();
                    let method_str = opts
                        .get("method")
                        .and_then(|v| v.as_str())
                        .unwrap_or("GET")
                        .to_uppercase();
                    let body = opts
                        .get("body")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    let headers: BTreeMap<String, String> = opts
                        .get("headers")
                        .and_then(|v| serde_json::from_value(v.clone()).ok())
                        .unwrap_or_default();

                    let fut = async move {
                        // Shared client (connection pool reused across fetches instead of a
                        // fresh TLS pool per call), plus a per-request timeout so the
                        // deadline holds even if the shared builder ever fell back to a
                        // default client.
                        static PLUGIN_HTTP_CLIENT: std::sync::OnceLock<reqwest::Client> =
                            std::sync::OnceLock::new();
                        let client = PLUGIN_HTTP_CLIENT
                            .get_or_init(|| {
                                reqwest::Client::builder()
                                    .timeout(std::time::Duration::from_millis(
                                        PLUGIN_CALL_TIMEOUT_MS,
                                    ))
                                    .connect_timeout(std::time::Duration::from_millis(
                                        PLUGIN_CALL_TIMEOUT_MS,
                                    ))
                                    .build()
                                    .unwrap_or_default()
                            })
                            .clone();
                        let method = reqwest::Method::from_bytes(method_str.as_bytes())
                            .unwrap_or(reqwest::Method::GET);
                        let mut req = client
                            .request(method, &url)
                            .timeout(std::time::Duration::from_millis(PLUGIN_CALL_TIMEOUT_MS));
                        for (k, v) in headers {
                            req = req.header(k, v);
                        }
                        if let Some(b) = body {
                            req = req.body(b);
                        }
                        match req.send().await {
                            Ok(mut resp) => {
                                let status = resp.status().as_u16();
                                // Streamed and capped: never pull an unbounded body into memory.
                                let mut bytes: Vec<u8> = Vec::new();
                                while bytes.len() < PLUGIN_NATIVE_MAX_OUTPUT_BYTES {
                                    match resp.chunk().await {
                                        Ok(Some(chunk)) => {
                                            let take = (PLUGIN_NATIVE_MAX_OUTPUT_BYTES
                                                - bytes.len())
                                            .min(chunk.len());
                                            bytes.extend_from_slice(&chunk[..take]);
                                            if take < chunk.len() {
                                                break;
                                            }
                                        }
                                        Ok(None) => break,
                                        Err(_) => break,
                                    }
                                }
                                let text = String::from_utf8_lossy(&bytes).to_string();
                                serde_json::json!({
                                    "ok": (200..300).contains(&status),
                                    "status": status,
                                    "body": text,
                                })
                            }
                            Err(e) => serde_json::json!({
                                "ok": false,
                                "status": 0,
                                "error": e.to_string(),
                                "body": "",
                            }),
                        }
                    };

                    let val = if let Some(h) = &rt_handle {
                        h.block_on(fut)
                    } else {
                        tokio::runtime::Runtime::new()
                            .map(|rt| rt.block_on(fut))
                            .unwrap_or_else(
                                |e| serde_json::json!({ "ok": false, "error": e.to_string() }),
                            )
                    };
                    val.to_string()
                },
            )?,
        )?;
    }

    // storage KV
    {
        let st = storage.clone();
        host.set(
            "storageGet",
            Function::new(ctx.clone(), move |key: String| -> String {
                match st.get(&key) {
                    Ok(Some(v)) => v.to_string(),
                    _ => String::new(),
                }
            })?,
        )?;
    }
    {
        let st = storage.clone();
        host.set(
            "storageSet",
            Function::new(ctx.clone(), move |key: String, val_json: String| {
                let val: serde_json::Value =
                    serde_json::from_str(&val_json).unwrap_or(serde_json::Value::Null);
                let _ = st.set(&key, &val);
            })?,
        )?;
    }
    {
        let st = storage.clone();
        host.set(
            "storageDelete",
            Function::new(ctx.clone(), move |key: String| -> bool {
                st.delete(&key).unwrap_or(false)
            })?,
        )?;
    }
    {
        let st = storage;
        host.set(
            "storageList",
            Function::new(ctx.clone(), move || -> String {
                let keys = st.list().unwrap_or_default();
                serde_json::to_string(&keys).unwrap_or_else(|_| "[]".to_string())
            })?,
        )?;
    }

    // settings
    {
        let dir = plugin_dir.to_path_buf();
        host.set(
            "settingsAll",
            Function::new(ctx.clone(), move || -> String {
                let map = load_settings(&dir);
                serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string())
            })?,
        )?;
    }
    {
        let dir = plugin_dir.to_path_buf();
        host.set(
            "settingsSet",
            Function::new(ctx.clone(), move |key: String, val_json: String| {
                let mut map = load_settings(&dir);
                let val: serde_json::Value =
                    serde_json::from_str(&val_json).unwrap_or(serde_json::Value::Null);
                map.insert(key, val);
                let _ = save_settings(&dir, &map);
            })?,
        )?;
    }

    // log
    {
        let pid = plugin_id.to_string();
        host.set(
            "log",
            Function::new(ctx.clone(), move |level: String, msg: String| {
                match level.as_str() {
                    "error" => tracing::error!(plugin = %pid, "{}", msg),
                    "warn" => tracing::warn!(plugin = %pid, "{}", msg),
                    _ => tracing::info!(plugin = %pid, "{}", msg),
                }
            })?,
        )?;
    }

    ctx.globals().set("__luna_host", host)?;
    Ok(())
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    /// The finding: one non-terminating plugin call used to wedge the shared actor thread forever,
    /// so every later call queued behind it. QuickJS polls the interrupt handler while it executes;
    /// this asserts the deadline stops the call and leaves the runtime usable.
    #[test]
    fn a_non_terminating_call_is_interrupted_and_the_runtime_survives() {
        let runtime = JsRuntime::new().expect("runtime");
        let deadline = install_call_deadline(&runtime);
        let context = JsContext::full(&runtime).expect("context");

        context.with(|ctx| {
            ctx.eval::<(), _>("globalThis.__luna_spin = () => { while (true) {} };")
                .expect("declare the spinning function");
        });

        let outcome = with_call_deadline(&deadline, 50, || {
            context.with(|ctx| -> Result<(), String> {
                let spin: Function = ctx
                    .globals()
                    .get("__luna_spin")
                    .map_err(|e| e.to_string())?;
                spin.call::<_, ()>(()).map_err(|e| e.to_string())
            })
        });

        let error = outcome.expect_err("a non-terminating call must not return");
        assert!(
            error.contains("exceeded 50ms"),
            "the error names the deadline: {error}"
        );
        assert_eq!(
            deadline.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the deadline is cleared once the call is over"
        );

        // The next call runs normally: the death was the call's, not the actor's.
        let value: i32 = context.with(|ctx| ctx.eval("40 + 2").expect("eval"));
        assert_eq!(value, 42);
    }
}
