<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/logo-dark.svg">
  <img src="docs/logo-light.svg" height="72" alt="clipr">
</picture>

**Game replay for GNOME on Wayland with an NVIDIA card, like ShadowPlay.**

![GNOME](https://img.shields.io/badge/GNOME-Wayland-4a86cf?logo=gnome&logoColor=white)
![NVIDIA](https://img.shields.io/badge/NVIDIA-NVENC-76b900?logo=nvidia&logoColor=white)
![Rust](https://img.shields.io/badge/made%20with-Rust-e86a35?logo=rust&logoColor=white)
![License](https://img.shields.io/badge/license-MIT-8e8e96)

<img src="docs/screenshot.png" alt="the clipr overlay, opened with Alt+Z" width="900">

</div>

clipr keeps the last few minutes of your screen in memory. Press Alt+F10 and
they're saved as an MP4.

- Keeps between 10 seconds and 10 minutes.
- Capture and encoding run on the GPU (dmabuf + NVENC, H.264, HEVC or AV1), so
  the impact on games is small.
- Records computer audio and the microphone, mixed or on separate tracks.
- Alt+F12 takes a screenshot.
- Alt+Z opens an overlay with the on/off switch, the gallery, a player, the
  settings and a per-app volume mixer.
- You can cut a clip from its timeline in the player. The cut is saved as a
  new clip that starts on a keyframe, so it plays anywhere.
- Starts by itself when you log in.

## Requirements

- GNOME on Wayland
- An NVIDIA card with the proprietary driver
- PipeWire
- FFmpeg with NVENC

Tested on Ubuntu 26.04, GNOME 50, an RTX 4060 with driver 595 and a
2560×1080 monitor at 60 FPS.

## Install

Dependencies on Ubuntu / Debian:

```bash
sudo apt install build-essential pkg-config libclang-dev libavcodec-dev libavformat-dev libavutil-dev libpipewire-0.3-dev libnotify-bin pulseaudio-utils git curl
```

Fedora (untested):

```bash
sudo dnf install gcc pkgconf-pkg-config clang-devel ffmpeg-free-devel pipewire-devel libnotify pulseaudio-utils git
```

Arch (untested):

```bash
sudo pacman -S --needed base-devel clang ffmpeg libpipewire libnotify libpulse git
```

Rust, if you don't have it:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Then build and install:

```bash
git clone https://github.com/eucomoareia/clipr.git
```

```bash
cd clipr && ./scripts/install.sh
```

The script installs to `~/.local` and doesn't need `sudo`. If the `clipr`
command isn't found, open a new terminal or log in again.

Open clipr from the app menu and click the power button next to the logo.
This starts the replay, sets it to start at login and creates the GNOME
shortcuts.

To update, run `git pull` and `./scripts/install.sh` again. The replay restarts
with the new version. If the button next to the logo shows a circular arrow,
the running replay is out of date and clicking it updates it.

## Usage

| Shortcut | |
| --- | --- |
| Alt+Z | open or close the overlay (Esc also closes it) |
| Alt+F10 | save a clip |
| Alt+F12 | take a screenshot |

Files go to `~/Videos/Clipes` as `Replay_<date>.mp4` and `Print_<date>.png`.
After each save a notification shows up with buttons to open the file or the
folder.

The overlay layout:

- Top bar: on/off (hover it to see the status), save clip, screenshot.
- Left: the volume mixer.
- Middle: the player. Space plays and pauses.
- Right: the Recording, Gallery and Settings tabs. Changes only take effect
  when you click Apply.

To cut a clip, drag the handles at the ends of its timeline and click Save
cut. The cut is saved as a new clip and the original isn't touched.

Commands:

| Command | |
| --- | --- |
| `clipr` | open the overlay |
| `clipr overlay` | open the overlay, or close it if it's open (used by Alt+Z) |
| `clipr save` | save a clip (used by Alt+F10) |
| `clipr print` | take a screenshot |
| `clipr cut FILE START END` | save the part of a clip from START to END, in seconds |
| `clipr status` | show whether the replay is running |
| `clipr install [options]` | same as Apply in the overlay; `clipr help` lists the options |
| `clipr uninstall` | turn the replay off and remove the shortcuts |
| `clipr daemon` | the replay service, run by systemd |

## Configuration

The settings are in `~/.config/clipr/config`, one `key=value` per line. Mine:

```ini
seconds=120
fps=60
dir=~/Videos/Clipes
monitor=HDMI-1
quality=very_high
codec=h264
system_audio=true
mic=true
separate_tracks=true
system_volume=100
mic_volume=100
key=<Alt>F10
print_key=<Alt>F1
overlay_key=<Alt>z
notify=true
sound=true
cursor=false
autostart=true
```

- `monitor`: leave it empty to use the largest monitor.
- `quality`: `medium`, `high`, `very_high` or `ultra`.
- `codec`: `h264`, `hevc` or `av1`.
- `separate_tracks`: puts the microphone on its own audio track.
- `key`, `print_key`, `overlay_key`: GNOME shortcut format, or `none`.
- `cursor`: draws the mouse cursor in the video.
- `autostart`: starts the replay when you log in.

## Uninstall

```bash
clipr uninstall
```

```bash
rm -rf ~/.local/bin/clipr ~/.local/share/clipr ~/.local/share/applications/clipr.desktop ~/.local/share/icons/hicolor/*/apps/clipr.* ~/.config/clipr
```

The first command stops the replay and removes the shortcuts. The second
removes the program and its settings. Your clips stay where they are.

## Limitations

- Only works with NVIDIA and GNOME.
- GNOME may show the screen sharing icon in the top bar while the replay runs.
- The replay is kept in RAM. On the desktop at 2560×1080 and very high quality
  that's around 40 MB per minute. Games use more.

## How it works

`clipr daemon` runs as a systemd user service, `clipr-replay.service`.

1. It asks GNOME to record the monitor through `org.gnome.Mutter.ScreenCast`.
   Frames come through PipeWire as dmabufs, already on the GPU. If GNOME
   doesn't offer dmabuf, they're uploaded from regular memory.
2. Each frame becomes an OpenGL texture and a shader converts it to NV12
   (BT.709).
3. CUDA copies the texture into an FFmpeg frame and NVENC encodes it.
4. Computer and microphone audio come from PipeWire and are encoded to AAC,
   in sync with the video clock.
5. The encoded packets for the last N seconds stay in memory. Saving writes
   them to an MP4, starting at a keyframe, without re-encoding.

`clipr save`, `clipr print` and the overlay talk to the service over
`$XDG_RUNTIME_DIR/clipr.sock`.

The overlay is a transparent maximized window drawn with
[egui](https://github.com/emilk/egui). It isn't fullscreen because GNOME with
NVIDIA makes fullscreen windows opaque. The player decodes with FFmpeg on the
CPU and plays audio through `pacat`. The mixer uses `pactl`. Save cut runs
`clipr cut`. If the start falls on a keyframe, it copies the video without
re-encoding. Otherwise it re-encodes the video of the cut (NVENC, or the CPU
encoder if there's no NVENC), about 3 times faster than real time at
2560×1080. Either way the file starts with a keyframe at time 0 and no edit
list hiding frames, so players that ignore edit lists don't freeze on the
first frame. Audio is always copied.

## Development

```bash
cargo test
```

```bash
cargo run --release
```

`CLIPR_SCREENSHOT=/tmp/overlay.png` opens the overlay in a 1600×900 window,
saves a picture of it and closes. `CLIPR_PANEL` picks the tab: `replay`,
`galeria` or `config`.

```bash
CLIPR_PANEL=galeria CLIPR_SCREENSHOT=/tmp/overlay.png cargo run --release
```

`CLIPR_VIEW=clip.mp4` opens a file in the player. `CLIPR_LOG=1` prints warnings
from egui and eframe.

## Credits

Logo font: [Hypik](https://mattcolewilson.com/resources) by Matt Wilson, free
for personal and commercial use (`assets/fonts/hypik-readme.txt`).

Icons: [Phosphor](https://phosphoricons.com), MIT license
(`assets/fonts/phosphor-LICENSE.txt`). Only the icons clipr uses are included.

## License

[MIT](LICENSE)
