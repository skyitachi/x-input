# xime — a native Chinese input method for Wayland

[![license](https://img.shields.io/github/license/skyitachi/xime?color=blue)](LICENSE)
[![release](https://img.shields.io/github/v/release/skyitachi/xime)](https://github.com/skyitachi/xime/releases)
[![CI](https://github.com/skyitachi/xime/actions/workflows/ci.yml/badge.svg)](https://github.com/skyitachi/xime/actions/workflows/ci.yml)

[中文](README.md) · English

![xime candidate window in action](xime-rs/docs/screenshots/overview.png)

xime speaks the Wayland input-method protocols directly (`zwp_input_method_v2`,
KWin's `zwp_input_method_v1`, and IBus for GNOME). It does **not** depend on the
fcitx/ibus frameworks, does not ask you to export `GTK_IM_MODULE` / `QT_IM_MODULE`,
and starts typing Chinese right after installing a single package.

## Features

- **One engine, three frontends** — native Wayland (`zwp_input_method_v2` / `v1`),
  IBus for GNOME/Mutter (`xime --ibus`), and an in-process fcitx5-D-Bus frontend for
  XWayland/X11 apps (`xime --both`, used by the `xime-both` launcher). All share the
  decoder, user history and renderer inside one process.
- **Ranking** — 352k-entry dictionary, 3-gram modified Kneser-Ney language model,
  fuzzy pinyin and typo tolerance, on-commit and typo learning.
- **Candidate window** — Slint software renderer with MSIME-style card / vertical /
  grid layouts and themes; color emoji and English word completion included.
- **Hot reload** — `[apps]` rules, layout and theme changes apply without restarting.
- **Zero-command install & one-click switching** — the first install takes over the session and
  snapshots the previous input method (upgrades never steal back a user-chosen fcitx5); uninstall
  restores it automatically. Switch between xime and fcitx5 from the `xime Settings` page, the
  desktop context menu, or the GNOME top-bar `zh` menu.

## Install (prebuilt packages)

Download the latest [Release](https://github.com/skyitachi/xime/releases) (currently v0.11.0):

```sh
# Debian / Ubuntu — amd64 for x86_64, arm64 for ARM64
sudo apt install ./xime_0.11.0_amd64.deb
# ARM64: sudo apt install ./xime_0.11.0_arm64.deb

# Arch / Omarchy and friends — x86_64 or aarch64
sudo pacman -U ./xime-0.11.0-1-x86_64.pkg.tar.zst
# ARM64: sudo pacman -U ./xime-0.11.0-1-aarch64.pkg.tar.zst

xime-setup --status     # check wiring and protocol self-test
```

The package hook runs `xime-setup --auto`: on KDE it writes `kwinrc`, on systems with
a systemd user session it enables `xime.service`, otherwise it adds a session startup
entry. First install takes over in a graphical session and saves the previous input
method to `~/.local/state/xime/prev-im.env`; upgrades only refresh without taking back a
user-chosen fcitx5, and uninstall restores the snapshot automatically. On GNOME, see
[docs/gnome-wayland-fcitx-switch.md](docs/gnome-wayland-fcitx-switch.md) for switching
between xime (IBus) and fcitx5 and for conflict troubleshooting; initial setup is covered
in [docs/ubuntu-xime-guide.md](docs/ubuntu-xime-guide.md). You can also switch via
`xime-switch xime` / `xime-switch fcitx5`, the `xime Settings` page, desktop actions, or
the GNOME top-bar `zh` menu, and `xime-setup --status` reports IBus / conflict diagnostics.

**Requirements**: x86_64 or ARM64 (aarch64) Linux with a Wayland session. The deb depends on `libc6`,
`libfontconfig1`, `libgcc-s1`. XWayland/X11 apps additionally need the `fcitx5-qt` /
`fcitx5-gtk` client modules (installed by `xime-setup --auto`). Since 0.10.0 the
candidate window is rendered by Slint and the main build links dynamic system
libraries; the earlier single-file musl static build is no longer maintained.

## Uninstall and recovery

An input method sits in the desktop session's input path, so know your way out first:

```sh
xime-switch fcitx5      # temporarily switch back to fcitx5 (or: xime-compat stop)
sudo apt remove xime    # Arch: sudo pacman -R xime; removal restores the previous input method
```

If the desktop still points at xime after removal:

- **KDE**: System Settings → Keyboard → Virtual Keyboard, select fcitx5 or none — or run
  `xime-setup --remove-kde-default`.
- **sway / Hyprland / labwc**: delete lines marked `# added by xime-setup` from your config
  and log in again.
- **systemd user unit**: `systemctl --user disable --now xime.service`.
- **Leftovers**: `~/.config/xime/` and `~/.local/state/xime/` can be removed; installing
  xime never removes your existing fcitx5.

## How it works

An input method is one endpoint of `zwp_input_method_v2`; applications are the other
endpoint of `zwp_text_input_v3`. They never talk to each other directly — the compositor
(KWin / wlroots) relays everything. No code injection, no environment variables.

| Compositor | Support | Notes |
|---|---|---|
| KDE Plasma (KWin) | ✅ | Uses `zwp_input_method_v1`; must be launched by KWin (`xime-setup` wires it) |
| sway / Hyprland / labwc / river | ✅ | Plain client on `zwp_input_method_v2` |
| GNOME (Mutter) | ✅ | Via IBus frontend (`xime --ibus`); Mutter does not implement the Wayland IM protocols |
| deepin (DDE) | ✅ | Via the D-Bus frontend |
| GTK3/4, Qt5/6, Chromium/Electron (Wayland) | ✅ | Native `zwp_text_input_v3` |
| XWayland / X11 apps | ✅ | Via `xime --both` + fcitx5 client modules |
| alacritty / kitty and other self-handling terminals | ❌ | They do not connect to `text_input_v3` |

More details: [docs/xime-key-flow.md](docs/xime-key-flow.md) (protocol flow, in Chinese),
[docs/xime-app-matrix.md](docs/xime-app-matrix.md) (tested app matrix).

## Build from source

Build dependencies: `cargo` (stable), `python3`, `pkg-config`, `libfontconfig1-dev`,
`libfreetype-dev`. Regenerating `data/*.bin` additionally needs `python3-opencc`, system
CJK fonts and (for the language model) the corpus pipeline; pre-generated data files are
committed, so normal builds reuse them.

```sh
cd xime-rs
./build.sh          # data check → compile → unit tests → packages in dist/
```

## Repository layout

| Path | Contents |
|---|---|
| [`xime-rs/`](xime-rs/README.md) | Main Rust workspace: `xime` (frontends, Slint shell, CLI), `xime-core` (engine, dictionary, n-gram, config), `xime-wl` (wire protocol, SHM) |
| [`wayland-ime/`](wayland-ime/README.md) | First C implementation — **frozen** since Nov 2026, kept as an auditable reference |
| [`docs/`](docs/) | Protocol walkthrough, compatibility matrix, design notes (Chinese) |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) / [`CHANGELOG.md`](CHANGELOG.md) | Contribution guide and release history (Chinese) |
| [`fcitx5-preedit-fix/`](fcitx5-preedit-fix/README.md) | Patch for an fcitx5 bug (unrelated to xime itself) |
| [`THIRD_PARTY.md`](THIRD_PARTY.md) | Third-party data, fonts and emoji: sources, attribution and licenses |

## Acknowledgements

Thanks to [MSIME](https://msime.app/) and the open-source
[`metasequoiaime/msime`](https://github.com/metasequoiaime/msime) project for
inspiration and reference on candidate-window styling, skins/themes, learning,
and dictionary data tooling.

## License

- Source code, scripts and tools: **MIT**, see [LICENSE](LICENSE).
- Dictionary / language-model / glyph / emoji data files carry their upstream licenses
  (MIT, CC BY-SA 4.0, CC BY 4.0, SIL OFL 1.1) — see [THIRD_PARTY.md](THIRD_PARTY.md).
