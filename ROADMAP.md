# ROADMAP

## planed features

- [x] extension system
- [ ] extensions repository
- [ ] rink ?

### extensions

1. Goals

- Allow users to create add-ons for _seekr_
- The plugin system should be as simple as possible.
- Extensions can be configured by the user

2. And Ways to achieve them

- Lua (easy, simple to integrate to rust)
- Add some level of GTK bindings for the lua interface. And useful functions.
- Extensions have a gtk box for themselves.
- Extensions run conditions: ANYQUERY, COMMAND (`/{extension} {query}`), CONTAINS

### extensions repository

_A place where to find or discover add-ons_

### rink ?

In addition to the calculator, a built-in tool
can be [rink](https://github.com/tiffany352/rink-rs/). Rink is a unit-aware calculator
that allow to make queries like `3 feet to meters` -> `0.9144 meter (length)`

## Bugs & Correctness

- [x] Fix app search sort comparator in `src/search.rs` (`b.cmp(a)` instead of `(b - a).cmp(a)`)
- [x] Scope `PluginUiEvent::Clear` in `src/ui/handler.rs` to only remove widgets belonging to `plugin_name`
- [x] Register `Escape` key handler unconditionally in `src/main.rs` (not only under `gtk-layer-shell` on Wayland)
- [x] Replace `dbus` crate single-instance handling (`src/bus.rs`) with `gtk::Application` (`HANDLES_COMMAND_LINE`) to avoid `.unwrap()` panics and hardcoded `/window/1` paths
- [x] Properly shell-escape `{ENTRY}` in macros (`src/main.rs`) and `exec` in `.desktop` launches (`src/app.rs`)

## UX & Keyboard Navigation

- [x] Add `Up`/`Down` arrow-key navigation across app and file results, with `Enter` to launch the selected (or top) result
- [x] Add `Tab` / `Right` key handling to accept `@macro` autocomplete suggestions from `completion_label`
- [x] Match app descriptions in addition to names, and add frecency-based ranking persisted in `$XDG_DATA_HOME/seekr`

## File Indexer & Search Performance

- [x] Implement incremental indexing in `src/indexer.rs` (store `mtime` in Tantivy schema, skip unchanged files on cold scan, and handle `FileRemoved` events)
- [x] Support substring/prefix matching for filenames (e.g., edge-ngram tokenizer or prefix/regex query)
- [x] Only reload Tantivy `IndexReader` after a successful commit rather than on every search
- [x] Debounce search input (`SearchEvent::Term` and `MessageToPlugins::Term`) by ~50-100ms
- [x] Bound icon cache with an LRU (`src/resources.rs`, `src/icons.rs`) and scale file icons to 96x96 instead of 512x512

## Plugin System

- [x] Isolate Lua VMs per plugin or use a bounded worker pool instead of spawning a thread per keystroke on a shared VM
- [x] Add hot-reload support for plugins, configuration, and `style.css` without restarting `seekr`

## Code Quality & Testing

- [x] Replace `IN_MACRO_MODE` global and CSS-class macro key storage in `src/main.rs` with a dedicated `UiState` struct
- [x] Add unit and integration tests for config/macro parsing, `get_exec`, `should_index`, and search ranking
