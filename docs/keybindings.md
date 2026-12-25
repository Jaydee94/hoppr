# Keybindings

## Browse mode (default)

| key                  | action                                                      |
| -------------------- | ----------------------------------------------------------- |
| `Tab`                | Toggle focus between Categories ↔ Hosts                     |
| `/`                  | Focus the search input (always starts a fresh query). Inside the search input it types a `/`, so names containing one can be searched. |
| `Esc`                | When in search: clear focus back to Hosts. Else: quit.      |
| `q`                  | Quit                                                        |
| `Ctrl+C`             | Quit (from any mode)                                        |
| `↑` / `k`            | Previous item                                               |
| `↓` / `j`            | Next item                                                   |
| `Enter`              | When in Hosts: connect. When in Search: confirm and return. |
| `t`                  | Open connection in a new terminal tab (if detected).        |
| `f`                  | Toggle star / favorite on the selected host.                |
| `Ctrl+A`             | Search all (toggle global vs. current category)             |
| `e`                  | Open the in-TUI settings menu                               |
| `Backspace`          | When in Search: delete a character                          |
| `Ctrl+U`             | When in Search: clear the query (stays in search focus)     |
| `?` / `F1`           | Toggle the in-app help overlay (Esc / `q` also closes it)   |

The letter keys, `/` and `?` are plain keys: pressed together with `Ctrl` or `Alt` they do nothing (`Ctrl+E` does not open the settings, `Alt+Q` does not quit). The chords are `Ctrl+C`, `Ctrl+A` and `Ctrl+U`. `Ctrl+Alt` together is how `AltGr` is reported on Windows and Linux, so such a key press counts as the character it types, not as a `Ctrl` chord.

### Virtual categories

Two virtual categories appear at the top of the category list when they have content:

- **🕒 Recent** — last 10 connections you made (persisted across sessions).
- **★ Starred** — hosts you marked with `f`. Select a host and press `f` again to unstar.

If a connection fails (`ssh` exits with `255`), hoppr waits for `Enter` before it returns, so the error stays readable, and the attempt is not added to Recent. A connection that drops later ends with the same code and is treated the same way.

Several hoppr windows can be open at once: a star or connection is added to what the others have saved. A favorites or history file that cannot be read is kept as `favorites.yaml.bak` / `history.yaml.bak`.

Both virtual categories support the normal search query and vim navigation.

Stars and history entries are stored by category and host name (history also by IP). When you rename a category, rename a host or change its IP in the settings editor, they follow along as soon as the change is saved; discarding the edit leaves them untouched. Renames made by editing the YAML by hand or arriving through a sync pull are not tracked.

Category and host names may contain `/`. A star is tied to exactly one category + host pair, so `eu/west` › `db` and `eu` › `west/db` are starred independently. A favorites file written by an older version, which stored such a star as the single string `eu/west/db`, is matched against the configured hosts on startup and again after a sync pull from the settings editor.

### Search behavior

The search query is split on whitespace into terms. A host is kept only when
**every** term is found (case-insensitively, as a substring) in **any** of the
host's metadata fields — name, IP, category, user, and port. Each term may match
a different field, so they combine as a logical AND across all of them.

For example, `entw ap x86` keeps the hosts where `entw`, `ap`, and `x86` each
appear somewhere in that host's combined metadata. An empty query matches
everything. `Ctrl+A` widens the same matching across all categories at once.

## Edit mode (settings)

Open with `e`. Esc returns to the previous screen.

If the config cannot be written, the reason is shown and the editor stays open with your edits.

Changes that reached the file while hoppr was open, from another hoppr window or a hand edit, are merged on save. If the same host, the `defaults` or the `sync` settings were changed in both places, nothing is saved: discard your edit and restart hoppr to see the current version.

If the editor has unsaved changes when you press `Esc` on the settings menu, hoppr shows an **unsaved changes prompt** instead of silently writing the config. Choose `[s]` to save and exit, `[d]` to discard your edits (back to what was last loaded or saved), or `[c]` (or `Esc`) to cancel and stay in the editor.

| key                  | action                                                      |
| -------------------- | ----------------------------------------------------------- |
| `↑↓ j k`             | Move within a list / between form fields                    |
| `Tab` / `Shift+Tab`  | Next / previous form field (in form views). In the Hosts view, cycles to the next / previous **category** — not the next panel. Use `↑↓` or `j`/`k` to move within the host list. |
| `Enter`              | Open the selected item · submit the current form            |
| `a`                  | Add a new category / host                                   |
| `r`                  | Rename / edit the selected item                             |
| `d`                  | Request deletion of the selected item (prompts `y/n`)       |
| `y` / `n`            | Confirm / cancel a pending delete prompt                    |
| `/`                  | Filter the current list (Categories / Hosts) by name        |
| `Ctrl+S`             | Save the config to disk (every editor view). In a form view — add / edit, connection defaults, central repo sync — the form is applied first; if it does not validate, the error is shown and nothing is written. Plain `s` only saves inside the unsaved-changes prompt. |
| `?` / `F1`           | Toggle the in-app help overlay (list views only)            |
| `Esc`                | Back to the previous screen. An add / edit form is abandoned; the connection defaults and central repo sync forms are applied first (see below). |

The letter keys above are plain keys: in the menu, the list views and the confirmation prompts, a letter pressed together with `Ctrl` or `Alt` is ignored (`Ctrl+D` does not delete, `Ctrl+Y` does not confirm). `Ctrl+S` and `Ctrl+C` are the only chords; `Ctrl+Alt+S` (`AltGr+S`) does not save.

Text inputs — the add / edit forms, connection defaults, the sync form, the list filters and the browse-mode search — likewise ignore a key pressed with `Ctrl` or `Alt` instead of typing its letter. `Ctrl+Alt` together is the exception: that is how `AltGr` is reported on Windows and Linux, so characters such as `@`, `{` or `\` typed through it are inserted as usual.

### Filter input (Categories / Hosts)

`/` opens a single-line filter at the top of the list. While the filter is focused:

| key                  | action                                                      |
| -------------------- | ----------------------------------------------------------- |
| typed characters     | Append to the query (case-insensitive `contains` on name)   |
| `Backspace`          | Delete a character                                          |
| `Enter`              | Close the input and move selection to the first match       |
| `Esc`                | Close the input (the filter stays applied — press `Esc` again to clear it) |

### Settings menu

```
▍ Manage categories
  Manage hosts
  Connection defaults
  Central repo sync
```

- **Manage categories** — list, add (`a`), rename (`r` / `Enter`), delete (`d` then confirm with `y`).
- **Manage hosts** — `Tab` / `Shift+Tab` cycle to the next / previous category. Use `↑↓` (or `j`/`k`) to move within the host list. Same `a/r/d` semantics; `d` opens a `y/n` confirmation modal so a stray keypress can't wipe an entry.
- **Connection defaults** — edit `defaults.command` (program), default port, default user. A `defaults.command` template keeps its `args` as long as the program name is unchanged; entering a different program replaces the template with the shorthand form. `Enter` applies the form; `Ctrl+S` applies it and writes the config to disk. `Esc` also applies what you typed before going back to the menu, so it is part of the next save (and of the unsaved-changes prompt); if the form does not validate, the error is shown and you stay in the form.
- **Central repo sync** — edit the `sync.*` block. Tab/↑↓ moves through the six form fields and the three action buttons underneath; `Space` toggles `auto-pull` / `auto-push`; `Enter` either applies the form (text fields), flips the toggle (booleans), or fires the button. `Ctrl+S` applies the form and saves, like the `[Save & push]` button. `Esc` applies typed text and toggles before going back to the menu, without contacting the repo.

### Sync editor controls

| element / key            | action                                                                 |
| ------------------------ | ---------------------------------------------------------------------- |
| `↑↓ Tab`                 | Move between fields and the three action buttons                       |
| `Space`                  | Toggle `auto-pull` / `auto-push` on the focused boolean row            |
| `Enter` on a text field  | Apply the form (auto-clones the repo if missing locally)               |
| `Enter` on a toggle      | Flip the boolean                                                       |
| `[Test]`                 | Read-only probe — `ls-remote` against the URL currently in the form    |
| `[Pull now]`             | Apply the form, then clone or pull (`config.yaml` is not written)      |
| `[Save & push]`          | Apply the form, write the local config to disk, push if `auto_push`    |
| `Ctrl+S`                 | Same as the `[Save & push]` button, from any field                     |
| `Esc`                    | Apply the form if it was edited (no clone, no pull), back to the menu  |

## Mnemonics

- `e` for **edit** — opens settings.
- `Ctrl+S` for **save** — flush to disk (works in every editor view; an open form is applied first).
- `r` for **rename / replace** — also acts as "edit selected".
- `/` from many TUIs you've used before.
