# seekr architecture v2

> Status: draft / design proposal — branch `arch-v2`
> Goal: a Raycast-class launcher on Linux: everything is a command, every item
> has actions, plugins own real stateful views, and actions decide whether the
> window stays open.

---

## 1. Why v2

| Today (v1)                                                                                                | Problem                                                            |
| --------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------ |
| Activating an app/file always sends `RequestClose` (`entry_button`, `file_button`)                        | No way to "copy path", "reveal", etc. without dismissing seekr     |
| Apps, files, calculator, rink, macros are special-cased in `main.rs` (~1400 lines)                        | Built-ins and plugins live in two different worlds; hard to extend |
| Plugins push one-shot widgets (`show_info_box`, `show_image_grid`, `show_console`) tied to a search `seq` | No state, no navigation, no in-place updates, no background work   |
| Only `ImageGrid` routes `onActivate`                                                                      | Most plugin interactivity is unreachable                           |
| Plugins shell out for everything (`curl`, `wl-copy`, `notify-send`)                                       | Fragile, slow, unportable, no feedback                             |
| Every Lua callback is interruptible by the per-line `check_validity` hook                                 | Long-lived work is impossible                                      |

What we keep: the Tantivy indexer, search ranking/frecency, rink integration,
per-plugin isolated Lua VMs, hot-reload, theming, single-instance
`gtk::Application` with `app.hold()`.

---

## 2. Core concepts

```
 ┌───────────────────────────── Core (Rust) ─────────────────────────────┐
 │                                                                       │
 │  Window / Renderer (GTK)  ◄──  Navigation Stack  ◄──  Action Dispatcher│
 │          ▲                          ▲                       ▲         │
 │          │ ViewModel                │ push/pop              │ run     │
 │          │                          │                       │         │
 │  Root Search (merges items from Providers, ranks, frecency)           │
 │          ▲                                                            │
 │          │ Item[]                                                     │
 │  ┌───────┴────────┬──────────────┬───────────────┬──────────────┐     │
 │  │ Apps provider  │ Files prov.  │ Calc/rink     │ Extension    │     │
 │  │ (built-in)     │ (built-in)   │ (built-in)    │ host (Lua…)  │     │
 │  └────────────────┴──────────────┴───────────────┴──────────────┘     │
 │                                                                       │
 │  Services: clipboard · storage · cache · http · process · toast ·     │
 │            notify · open · preferences · tasks/timers                 │
 └───────────────────────────────────────────────────────────────────────┘
```

- **Provider**: anything that contributes items to root search and/or
  exposes commands. Built-ins and extensions implement the same trait.
- **Command**: a named entry point (`Search Clipboard`, `Define Word`,
  `Toggle Wi-Fi`). Commands appear as items in root search.
- **View**: what a command renders: `List`, `Grid`, `Detail`, `Form`.
- **Item**: a row/cell in a List/Grid. Carries its own actions.
- **Action**: something the user can do on an item or view, with an explicit
  post-action window policy.
- **Navigation stack**: views are pushed/popped; root search is the bottom.

---

## 3. Data model

These types are the contract between core and providers. They are
`serde`-serializable so the same model can later cross a process boundary.

```rust
pub struct ItemId(pub String);
pub struct ViewId(pub u64);          // unique per view instance
pub struct ProviderId(pub String);   // "apps", "files", "ext:clipboard"

pub struct Item {
    pub id: ItemId,
    pub title: String,
    pub subtitle: Option<String>,
    pub icon: Option<Icon>,
    pub keywords: Vec<String>,           // extra match terms
    pub accessories: Vec<Accessory>,     // right-side badges
    pub actions: Vec<Action>,            // [0] = primary, [1] = secondary
    pub detail: Option<Detail>,          // optional side preview (List w/ detail)
}

pub enum Icon {
    Themed(String),        // freedesktop icon name
    Path(PathBuf),
    Url(String),
    Emoji(String),
    Color(String),         // swatch
}

pub enum Accessory {
    Text(String),
    Tag { text: String, color: Option<String> },
    Date(i64),
    Progress(f32),         // 0.0..=1.0
    Icon(Icon),
}

pub struct Action {
    pub id: String,
    pub title: String,
    pub icon: Option<Icon>,
    pub shortcut: Option<Shortcut>,      // e.g. "ctrl+c"
    pub style: ActionStyle,              // Regular | Destructive
    pub kind: ActionKind,
    pub after: AfterAction,
}

pub enum ActionKind {
    // Handled by core, no round-trip to the provider:
    Open { target: String, with: Option<String> },   // xdg-open / app id
    CopyToClipboard { content: String },
    Paste { content: String },                       // copy + close + paste into prev window
    ShowInFolder { path: PathBuf },
    PushView { command: String, args: serde_json::Value },
    // Delegated to the provider (Lua callback):
    Callback { payload: serde_json::Value },
}

pub enum AfterAction {
    Close,          // hide window (default for Open / Paste)
    Stay,           // keep window and current view (default for Copy, Callback)
    Pop,            // pop current view
    PopToRoot,
    Refresh,        // re-run current view's data source
}
```

### Defaults for `after`

| ActionKind        | default `after`           | Example                              |
| ----------------- | ------------------------- | ------------------------------------ |
| `Open`            | `Close`                   | launch app, open URL                 |
| `Paste`           | `Close`                   | emoji picker, snippets               |
| `CopyToClipboard` | `Stay` (+ toast "Copied") | copy path, copy hex color            |
| `ShowInFolder`    | `Close`                   | reveal file                          |
| `PushView`        | n/a (pushes)              | open sub-list                        |
| `Callback`        | `Stay`                    | toggle Wi-Fi, delete clipboard entry |

Providers can override per action. Holding a modifier (e.g. `Shift+Enter`)
can force `Stay` for any action: a "keep open" escape hatch.

---

## 4. Views

```rust
pub enum ViewModel {
    List(ListView),
    Grid(GridView),
    Detail(Detail),
    Form(FormView),
}

pub struct ListView {
    pub search: SearchMode,               // Filter (core filters) | Custom (provider handles query)
    pub placeholder: Option<String>,
    pub sections: Vec<Section>,           // Section { title, items }
    pub show_detail: bool,                // split view with item.detail
    pub loading: bool,
    pub empty: Option<EmptyView>,
    pub actions: Vec<Action>,             // view-level actions (no item selected)
}

pub struct GridView { /* like ListView, items rendered as cells, `columns`, `aspect` */ }

pub struct Detail {
    pub markdown: String,                 // rendered to GTK (Pango / TextView)
    pub metadata: Vec<(String, String)>,  // key/value table on the side
    pub actions: Vec<Action>,
}

pub struct FormView {
    pub fields: Vec<FormField>,           // TextField, TextArea, Checkbox, Dropdown, Date, FilePicker, Slider
    pub submit: Action,                   // Callback receives field values
}
```

The old widgets map onto this:

| v1 widget / proposal        | v2                                                                                                        |
| --------------------------- | --------------------------------------------------------------------------------------------------------- |
| `InfoBox`                   | `Detail`                                                                                                  |
| `ImageGrid`                 | `Grid`                                                                                                    |
| `Console`                   | `Detail` fed by a streaming task (monospace block), or a dedicated `Accessory`-less `Terminal` view later |
| result list, table, actions | `List` + `Item.actions` + `Detail.metadata`                                                               |
| progress, color             | `Accessory::Progress`, `Icon::Color`                                                                      |
| slider / toggle             | `Form` fields, or `Callback` actions with `Stay` + `Refresh`                                              |

### Navigation stack

```rust
struct NavEntry {
    view_id: ViewId,
    provider: ProviderId,
    command: String,
    model: ViewModel,
    query: String,           // search text belongs to the view
    selection: Option<ItemId>,
}
```

- `Enter` → primary action, `Ctrl+Enter` → secondary, `Ctrl+K` → action panel
  (searchable list of all actions on the selected item + view actions),
  action shortcuts work directly.
- `Esc` → pop; at root, hide window. `Ctrl+Esc` / `Alt+Esc` → pop to root.
- `Backspace` on empty query → pop.
- Events from a provider addressed to a `ViewId` that is no longer on the
  stack are dropped. **This replaces the v1 `seq` / `NewSearch` / `Clear` dance.**

### Window lifecycle

- `hide` ≠ `reset`. Hiding keeps the stack.
- On re-show: if hidden for less than `pop_to_root_after` (config, default 90s), restore
  stack + query; else pop to root and clear the query.
- `AfterAction::Close` hides; it does not destroy views until the timeout.

---

## 5. Provider trait (core side)

```rust
#[async_trait]
pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;
    fn commands(&self) -> Vec<CommandInfo>;   // shown in root search

    /// Items contributed directly to root search for `query` (optional).
    async fn root_items(&self, query: &str, cx: &Cx) -> Vec<Item> { vec![] }

    /// Open a command → initial view (or None for no-view commands).
    async fn open(&self, command: &str, args: serde_json::Value, cx: &Cx)
        -> Result<Option<ViewModel>>;

    /// Query changed in a view with SearchMode::Custom.
    async fn search(&self, view: ViewId, query: &str, cx: &Cx) -> Result<Option<ViewModel>>;

    /// A Callback action fired.
    async fn action(&self, view: Option<ViewId>, item: Option<ItemId>,
                    payload: serde_json::Value, cx: &Cx) -> Result<()>;
}

pub struct CommandInfo {
    pub name: String,            // "search-clipboard"
    pub title: String,           // "Search Clipboard"
    pub subtitle: Option<String>,
    pub icon: Option<Icon>,
    pub mode: CommandMode,       // View | NoView | Background { interval }
    pub keyword: Option<String>, // optional "/clip" style alias (v1 `command=` trigger)
    pub arguments: Vec<ArgSpec>, // inline args typed after the command name
}
```

`Cx` gives access to services and lets a provider push updates at any time:

```rust
impl Cx {
    fn update_view(&self, view: ViewId, model: ViewModel);
    fn patch_items(&self, view: ViewId, patch: ItemsPatch); // add/remove/replace by ItemId
    fn push_view(&self, model: ViewModel) -> ViewId;
    fn pop(&self);
    fn toast(&self, style: ToastStyle, title: &str, message: Option<&str>);
    fn hud(&self, text: &str);           // toast shown after window hides
    fn services(&self) -> &Services;
}
```

Built-ins implemented as providers: `apps`, `files`, `calculator`, `rink`,
`macros`, `system` (lock/suspend/reboot/quit seekr), `extensions` (manage
plugins), `tasks` (running background tasks).

Apps get actions for free: Open · Open in terminal · Show desktop file ·
Copy exec · Hide from results. Files: Open · Open with… · Show in folder ·
Copy path · Copy file · Move to trash (`Refresh`).

---

## 6. Extension host & Lua API v2

Each extension keeps its own isolated Lua VM and worker thread (as in v1).
The extension host adapts it to the `Provider` trait.

### Cancellation

- Callbacks triggered by **typing** (`onSearch`) remain interruptible: a
  newer query for the **same view** cancels the running one.
- Action callbacks, task events, timers, `onStartup` are **not**
  interruptible by typing. They get a CPU-time budget instead (configurable,
  e.g. 2 s), after which the hook aborts them with an error toast.

### Manifest

```lua
--- @meta '../seekr.lua'
return seekr.extension {
  name = "clipboard",
  title = "Clipboard History",
  api_version = 2,
  icon = "edit-paste",
  preferences = {
    { name = "max_items", type = "number", default = 200, title = "Max items" },
  },
  commands = {
    {
      name = "search",
      title = "Search Clipboard",
      keyword = "clip",
      mode = "view",
      run = function(ctx, args) return ClipboardList(ctx) end,
    },
    {
      name = "clear",
      title = "Clear Clipboard History",
      mode = "no-view",
      run = function(ctx) storage.clear(); ctx:hud("Cleared") end,
    },
    {
      name = "watch",
      title = "Clipboard Watcher",
      mode = "background",
      run = function(ctx) start_watcher(ctx) end,
    },
  },
}
```

### Views from Lua

````lua
local function ClipboardList(ctx)
  return seekr.List {
    search = "filter",                       -- core filters by title/keywords
    placeholder = "Search clipboard…",
    show_detail = true,
    items = map(storage.get("entries") or {}, function(e)
      return {
        id = e.id,
        title = e.preview,
        accessories = { { date = e.time } },
        detail = { markdown = "```\n" .. e.text .. "\n```" },
        actions = {
          seekr.action.paste(e.text),                         -- Close
          seekr.action.copy(e.text),                          -- Stay + toast
          {
            title = "Delete Entry", shortcut = "ctrl+x", style = "destructive",
            after = "refresh",
            run = function() remove_entry(e.id) end,          -- Callback
          },
        },
      }
    end),
  }
end
````

- A view-returning function can be re-invoked by core on `Refresh`.
- `run` closures are registered in the VM and referenced by an opaque
  payload. They are released when their view leaves the stack.
- `search = "custom"` + `onSearch = function(ctx, q) ... return items end` for
  providers that query remotely (dictionary, GitHub, …).

### Updating a live view

```lua
local view = ctx:push(seekr.Detail { markdown = "Downloading…" })
local task = seekr.task.spawn { cmd = { "yt-dlp", url }, label = "yt-dlp" }
task:on_line(function(line)
  local pct = parse_progress(line)
  if pct then view:update { markdown = string.format("**%d%%**", pct) } end
end)
task:on_exit(function(code)
  seekr.notify(code == 0 and "Download finished" or "Download failed")
end)
```

`view:update` on a popped/dead view is a no-op.

### Services (`seekr.*`)

| Namespace                                            | Functions                                                                                                     |
| ---------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `seekr.clipboard`                                    | `copy(text)`, `paste(text)`, `read()`                                                                         |
| `seekr.storage`                                      | per-extension persistent KV: `get`, `set`, `remove`, `clear` (JSON in `$XDG_DATA_HOME/seekr/ext/<name>.json`) |
| `seekr.cache`                                        | per-extension cache dir + `get/set` with TTL                                                                  |
| `seekr.http`                                         | `get/post` → `{ status, headers, body, json() }` (runs off the Lua thread, resumes via coroutine)             |
| `seekr.process`                                      | `run(argv)` → `{ code, stdout, stderr }`; argv form avoids shell-escaping bugs                                |
| `seekr.task`                                         | `spawn{cmd,label}` → handle with `on_line`, `on_exit`, `cancel`                                               |
| `seekr.timer`                                        | `every(seconds, fn)`, `after(seconds, fn)` (min interval enforced)                                            |
| `seekr.open`                                         | `open(target, app?)`, `show_in_folder(path)`                                                                  |
| `seekr.toast` / `seekr.hud` / `seekr.notify`         | feedback in window / after close / desktop notification                                                       |
| `seekr.prefs`                                        | read the extension's declared preferences                                                                     |
| `seekr.env`, `seekr.log`, `seekr.glob`, `seekr.json` | kept from v1                                                                                                  |

Long operations (`http`, `process.run`) yield the Lua coroutine so the worker
thread stays responsive and other callbacks can run in between.

### Preferences

Declared in the manifest, stored in seekr's config under
`[extensions.<name>]`, editable through an auto-generated `Form` view
(`Extensions → <name> → Preferences`). Required preferences that are missing
make the command open the preferences form first.

---

## 7. Background commands & tasks

- `mode = "background"` commands start on load (`onStartup` equivalent) and may
  register timers/tasks; they never render UI directly but can update storage
  and live views, toast, and notify.
- Tasks are owned by core (tokio), run in their own process group, and are
  killed on extension reload/unload and on `seekr --stop`.
- The built-in **Tasks** command lists running tasks (extension, label,
  uptime) with `Cancel` actions.
- Timers have a minimum interval (5 s) and are paused while the system is
  suspended (if logind is available).

Use cases: long jobs (yt-dlp, rsync, builds) with progress + notification;
pomodoro/reminders; prefetching (weather, mail, GitHub notifications) so views
open instantly; watchers (clipboard via `wl-paste --watch`, image index).

---

## 8. Root search

1. Query is sent to all providers' `root_items` (debounced, as today) plus the
   command index (titles, keywords, aliases of all `CommandInfo`).
2. Results are merged into sections (Commands, Applications, Files,
   Calculator, extension sections) and ranked with the existing frecency
   store, now keyed by `(provider, item_id)` / `(provider, command)`.
3. Inline arguments: `clip foo` or `/clip foo` opens the command with the
   argument pre-filled (compatible with v1 `command=` triggers).
4. Fallback commands: when nothing matches, configurable fallbacks
   ("Search web for …", "Define …", "Run in shell …").

---

## 9. Optional: out-of-process extensions

Because every core↔provider message is a serde type, the extension host can
also speak **JSON-RPC over stdio** to a child process:

```
core → ext:  open {command, args} · search {view, query} · action {view, item, payload} · event {task|timer}
ext → core:  view.update · view.push · view.pop · toast · clipboard.copy · storage.* · …
```

This opens extensions in any language (Python, JS, Rust binaries) without
changing the UI side. Lua stays the first-class, zero-setup, in-process option.
Not required for the first milestones.

---

## 10. Compatibility with v1 plugins

- **Breaking release**: there is no legacy provider and no v1 adapter.
- Plugins declaring `api_version = 1` (or no `api_version`) are refused at
  load time with a clear log message and an entry in the Extensions view
  ("needs to be ported to API v2"), instead of failing silently.
- The bundled plugins (`dictionary`, `shell`, `image_search`) are ported to
  v2 as part of Phase 2.
- `seekr.lua` meta file is rewritten for v2; the v1 functions are removed.
- The CHANGELOG ships a migration guide for third-party plugin authors
  (v1 → v2 mapping: `triggers` → `commands`/`keyword`, `onInput`/`onEnter` →
  `onSearch`/actions, `show_*` → views, `seekr:exec`/`seekr:read` →
  `seekr.process`).

---

## 11. Code layout

```
src/
  main.rs                 # args, Application, wiring only
  core/
    model.rs              # Item, Action, ViewModel, … (serde)
    nav.rs                # navigation stack, lifecycle timeout
    dispatch.rs           # action execution + AfterAction policy
    root_search.rs        # merge/rank across providers, frecency
    services/             # clipboard, storage, cache, http, process, tasks, toast
  providers/
    apps.rs  files.rs  calculator.rs  rink.rs  macros.rs  system.rs  tasks.rs
  ext/
    host.rs               # Provider impl over a Lua worker
    lua_api.rs            # seekr.* bindings
    rpc.rs                # (later) out-of-process
  ui/
    window.rs  search_bar.rs  action_panel.rs  toast.rs
    views/ list.rs grid.rs detail.rs form.rs
  indexer.rs  conf.rs  locale.rs  icons.rs  resources.rs   # kept
```

---

## 12. Phased plan

**Phase 0: Prep**

- Split `main.rs` into `ui/window.rs`, `ui/search_bar.rs`, keyboard handling.
- Introduce `core/model.rs` types (no behaviour change).

**Phase 1: Items & actions (fixes "don't dismiss")**

- `ActionKind` + `AfterAction` + dispatcher.
- Port apps and files to the `Provider` trait and `Item`s.
- Action panel (`Ctrl+K`), secondary action (`Ctrl+Enter`), per-action shortcuts.
- Toast widget.

**Phase 2: Views & navigation**

- Navigation stack, List + Detail renderers, hide≠reset lifecycle.
- Lua API v2: manifest, `seekr.List`, `seekr.Detail`, actions with `run`.
- Port the bundled plugins (`dictionary`, `shell`, `image_search`) to v2.
- Refuse `api_version = 1` plugins with a clear message; write the v1 → v2
  migration guide.

**Phase 3: Services**

- clipboard, storage, cache, http (coroutine), process (argv), prefs + Form view.
- Grid view.

**Phase 4: Background**

- Tasks, timers, background commands, Tasks command, notifications.
- Live view updates from tasks.

**Phase 5: Ecosystem**

- Fallback commands, inline arguments.
- Out-of-process JSON-RPC extensions.
- Extension repository (ROADMAP).

Phases 0 and 1 don't change the plugin API and can be merged to `master` on
their own. Phase 2 removes the v1 plugin API, so Phase 2 onwards lands as
one breaking release (merged together from `arch-v2`), with the bundled
plugins already ported.

---

## 13. Open questions

1. **Markdown rendering in GTK**: Pango markup subset, a small markdown→Pango
   converter, or `GtkTextView` with tags? (Images in Detail?)
2. **Paste into previous window**: on Wayland this needs `wtype`/`ydotool`
   or a virtual-keyboard protocol; make `Paste` degrade to `Copy` + HUD when
   unavailable?
3. **Lua async model**: coroutines resumed by the worker loop vs. callbacks
   only. (Coroutines give much nicer plugin code; recommended.)
4. **Frecency migration**: map existing app frecency keys to
   `(apps, desktop_id)`.
5. **Theming**: new widgets (action panel, toast, detail split) need CSS
   classes in all bundled themes (`m3`, `brutalist`, `terminal`).
6. **Security model**: extensions are trusted code (same as v1). Should
   manifests declare capabilities (`http`, `process`, `clipboard`) for display
   in the Extensions view, even if not enforced?
