# Homewire in detail

For everyday use the two apps are enough; see the [README](../README.md). This describes the command-line programs, which do the same without windows, and how everything works. They come from building the project (section 7).

```
desktop                                                     laptop
DXGI capture -> GPU scale/convert -> GPU H.264   ==QUIC==>  CPU decode -> window + HUD
SendInput    <- ordered input, released on loss  <=TLS1.3=  mouse, keys, scroll, clipboard
```

| Folder | What it holds |
|---|---|
| `host/` | Windows host: capture, encoder, input, quality control, kill switch |
| `client/` | Laptop viewer: decode, input, HUD, roaming and reconnect |
| `app/` | The two apps, `HomewireHost` and `HomewireClient`, on top of `host/` and `client/` |
| `proto/` | Shared: keys and pairing, TLS and QUIC setup, messages, telemetry |
| `scripts/` | Setup, firewall, autostart, builds, and `netlab/` (the `hwnet` tool: benchmarks, impairment, soak, reports) |

Test results and what was *not* tested: [TEST_REPORT.md](TEST_REPORT.md).

## 1. Set up the desktop

Unpack to a folder that stays put, for example `C:\Homewire`. Then, in PowerShell opened **as administrator**:

```powershell
cd C:\Homewire
powershell -ExecutionPolicy Bypass -File scripts\setup-host.ps1 -Exe C:\Homewire\homewire-host.exe
```

This creates the key and certificate and adds two firewall rules. If it warns that your home network is "Public", run the command it prints.

Check capture and the GPU encoder before involving the network:

```powershell
.\homewire-host.exe monitors
.\homewire-host.exe probe
```

`Encoder:` should name NVENC, AMF or Quick Sync. If it says `openh264 (CPU)`, the reason is printed above it; streaming still works but uses the desktop's CPU.

## 2. Pair once

Desktop:

```powershell
.\homewire-host.exe pair
```

It prints a complete command for the laptop. Run that there within five minutes (on Linux, `./homewire-client`). The code contains the desktop's fingerprint and a one-time secret, so neither side can be impersonated. Move it by USB stick or type it; dashes and upper/lower case do not matter.

To do it without a code, exchange fingerprints by hand: run `init` on both, then `trust add <other side's fingerprint> <name>` on both.

## 3. Use it

Desktop:

```powershell
.\homewire-host.exe run
```

Laptop:

```powershell
.\homewire-client.exe connect 192.168.1.20 --log-dir logs
```

Give several addresses if the desktop has both Ethernet and Wi-Fi; all are tried at once. After the first connection the laptop learns the others by itself. A fixed DHCP lease for the desktop in your router saves looking the address up.

Useful options, host: `--max-height 1440`, `--max-mbps 50`, `--max-fps 30`, `--monitor 1`, `--clipboard`, `--view-only`, `--bind 192.168.1.20`, `--rotate-minutes 5`, `--source dxgi-cpu|gdi`. Laptop: `--fullscreen`, `--clipboard`, `--tier 3`, `--no-hud`, `--headless`.

To start the host at sign-in with the rights to control administrator windows: `scripts\autostart.ps1`. To undo everything: `scripts\remove-host.ps1`.

### Keys

On the laptop, **Ctrl+Alt+Enter** moves keyboard and mouse between remote Windows and the laptop. In full screen it also leaves full screen, and pressing it again returns there. **Ctrl+Alt+End** opens Task Manager on the desktop and **Ctrl+Alt+Home** minimises everything there.

In full screen every key goes to the desktop, whatever the setting for shortcuts says. Windows keeps only Ctrl+Alt+Del, and sometimes Win+L, for the laptop itself. While the laptop has control, nothing you type or click is sent, and held keys are released first.

The others, all with **Ctrl+Alt+Shift**:

| Key | Action |
|---|---|
| **Q** | Panic: disconnect and quit at once |
| H | Diagnostics overlay on/off |
| S | Small line with frame rate, delay and kind of link |
| M | Capture the mouse (relative motion, for games and 3D tools) |
| F | Full screen |
| C | Clipboard sharing on/off (the host must run with `--clipboard`) |
| G | In a window: send Win, Alt+Tab, Alt+F4 and similar to the desktop, or keep them here |
| N | Next monitor |
| 1 to 6, 0 | Fix the quality tier; 0 = automatic |
| K, R | Ask for a fresh picture; force a reconnect |

On the desktop, **Ctrl+Alt+Shift+F12** is the kill switch. It drops the laptop, releases every held key and refuses connections until pressed again.

### Overlay and logs

The overlay shows link type and interface, RTT, jitter, delay from capture to picture, traffic, frame rates at each stage, queues, dropped frames, quality tier and bitrate, CPU, disconnects, link moves, the last reason and the latest events. `--log-dir` writes the same numbers every second to `homewire-client.csv` and, with all events, to `homewire-client.jsonl`. Times in events are UTC.

"Dropped" counts frames replaced by a newer keyframe. "Not sent" counts pictures the host skipped *before* encoding because the network or laptop was behind; those cost smoothness, never damage.

## 4. Firewall

| Port | Used by | Open when |
|---|---|---|
| UDP 47990 inbound, desktop | `homewire-host run` | always |
| UDP 47991 inbound, desktop | `homewire-host pair` | only answers while pairing |
| UDP 47993 inbound, desktop | search: lets the laptop find the desktop | always |
| UDP and TCP 47992 inbound, desktop | `hwnet serve` | only while benchmarking |

The rules allow only the program itself, only from `LocalSubnet`, only on Private networks. The laptop needs no inbound rule. **Do not forward any of these ports in the router.** The desktop app's Check page makes one equivalent rule named Homewire. By hand, the main rule is:

```powershell
New-NetFirewallRule -DisplayName 'Homewire host' -Direction Inbound -Action Allow -Protocol UDP `
  -LocalPort 47990 -Program C:\Homewire\homewire-host.exe -RemoteAddress LocalSubnet -Profile Private
```

If laptop and desktop are on different subnets or a guest Wi-Fi, traffic between them is blocked by the router or this rule. Put both on the same network, or widen `-RemoteAddress` to the other subnet.

## 5. Security model

* TLS 1.3 only, inside QUIC, with certificates on both sides. Key exchange is hybrid X25519 + ML-KEM-768.
* No certificate authority: each side accepts exactly the SHA-256 fingerprints in its own `trusted_peers.txt`. Deleting a line (or `trust remove`) ends a running session within about a second.
* Pairing in the apps compares six digits. The desktop commits to its random number before seeing the laptop's, so somebody in the middle gets one blind guess in a million per attempt.
* Searching reveals nothing useful to strangers: the desktop's answer can only be recognised by a laptop that already knows its fingerprint. Its name is told only while the pairing window is open.
* Replay: session tickets and 0-RTT are off, QUIC rejects repeated packets, resume tokens are single-use and bound to the client's certificate.
* Rotation: traffic keys and the resume token change every 10 minutes (`--rotate-minutes`). `homewire-host init --rotate` replaces the long-term key; pair again afterwards.
* The host listens on LAN addresses only, one socket per address, ignores packets from public addresses, and refuses to bind to one. Ten rejected certificates from an address in a minute block that address for a minute.
* Private keys are in `%LOCALAPPDATA%\homewire` (Windows) or `~/.config/homewire` (Linux, mode 600). They are not encrypted at rest: anyone who can read your user profile can use them.

## 6. Test your network

On the desktop: `scripts\bench-firewall.ps1 -Exe C:\Homewire\hwnet.exe` (elevated), then `.\hwnet.exe serve`. On the laptop, once per place and link:

```powershell
.\hwnet.exe bench 192.168.1.20 --label ethernet     --out bench.jsonl
.\hwnet.exe bench 192.168.1.20 --label wifi-kitchen --out bench.jsonl
```

It reports throughput both ways, loss and jitter of a 25 Mbps stream, and bufferbloat: how far the round trip rises while the link is full. Run it while someone else downloads something to see the router under load. If Wi-Fi scores D or F, switching on SQM or "smart queue" in the router helps more than any setting here. Close the port afterwards with `scripts\bench-firewall.ps1 -Close`.

`.\hwnet.exe decode-bench` on the laptop shows the CPU cost of each quality tier on that machine.

**A bad link on purpose**, on the laptop:

```powershell
.\hwnet.exe impair 192.168.1.20 --loss 3 --delay 5 --jitter 15 --rate 20 --blackout-every 60 --blackout-ms 3000 --switch-every 25
.\homewire-client.exe connect 127.0.0.1:48990 --fixed-address --log-dir logs-bad
```

`--fixed-address` keeps the viewer on the bad link; without it, a reconnect could go straight to the desktop. `.\hwnet.exe soak --minutes 60` runs both ends in one process over a link that changes on a schedule.

**Live Ethernet and Wi-Fi test:**

1. Leave Wi-Fi connected while the cable is in. Then unplugging is a switch between two working links, not a wait for Wi-Fi to join.
2. Connect with `--log-dir logs` and keep something moving on the screen.
3. Pull the cable, wait 15 s, plug it in, wait 15 s. Repeat ten times.
4. Switch Wi-Fi off and pull the cable, then switch Wi-Fi on. Repeat three times.
5. Walk to where the laptop changes access point or band.
6. Hold a key while pulling the cable; the desktop must let go of it within two seconds.
7. Run `.\hwnet.exe report logs\homewire-client.jsonl`.

## 7. Build it yourself

**On Windows** (Rust with the MSVC toolchain):

```powershell
winget install Rustlang.Rustup Kitware.CMake NASM.NASM
winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
# new PowerShell window, with NASM on the PATH:
$env:Path += ';C:\Program Files\NASM'
cargo build --release --locked --workspace
cargo test  --release --locked --workspace
```

The programs are in `target\release`. **On Linux** (laptop side): install `build-essential cmake nasm libx11-dev libxkbcommon-dev libwayland-dev`, then the same two `cargo` commands. Windows programs from Linux: `scripts/build_windows_from_linux.sh`. Everything downloads from crates.io at build time only; exact versions are pinned in `Cargo.lock`.

With root on Linux, `scripts/roam_test_linux.sh 5` repeats the real unplug test in network namespaces.

## 8. When something is wrong

| You see | Do this |
|---|---|
| `the host does not answer` | Is `run` active? Is the network Private? Was the .exe moved after `setup-host.ps1`? The rule names its path |
| `the host does not trust this laptop` | Pair again |
| `host is locked by its kill switch` | Press Ctrl+Alt+Shift+F12 on the desktop |
| "The host shows a protected screen" | A UAC prompt or the lock screen; see limits below |
| Clicks do nothing in one window | That window runs as administrator; start the host as administrator too |
| Tier drops with "laptop CPU is busy" | `hwnet decode-bench`; try `--max-fps 30` or `--max-height 900` on the host |
| Tier drops with "network is slow" | `hwnet bench` in that spot |
| `probe` fails or shows a black picture | Try `--source dxgi-cpu`, then `--source gdi` |

## 9. Limits you should know

* **UAC prompts, the lock screen and Ctrl+Alt+Del** are on a protected desktop that Windows hides from normal programs. The stream stays connected and says so, but you must answer them at the desktop. Only a service running as SYSTEM could show them, and this is not one. After a reboot, someone has to sign in at the desktop first.
* **Ctrl+Alt+Del** pressed on the laptop always stays on the laptop.
* **Wake-on-LAN** is a plain broadcast without encryption; that is how network cards work. It carries only the card's address and can do nothing but switch the computer on.
* **Protected video** (Netflix and similar) appears black. That is copy protection.
* **Unplugging with Wi-Fi off** takes as long as Windows needs to join Wi-Fi, typically a few seconds. No program can shorten that.
* **If the desktop itself changes address**, that is a reconnect, not a seamless move: QUIC lets only the client move.
* **No sound** is streamed. One laptop at a time. Clipboard: text only, up to 1 MB.
* **Colour** is 4:2:0, so thin coloured text looks slightly soft. HDR desktops are shown as SDR.
* **Relative mouse mode** goes through the desktop's pointer acceleration.
* **On a Linux laptop**, the window manager may keep Alt+Tab and Super for itself.
* The .exe files are not code-signed, so SmartScreen may ask once and Smart App Control may block them.
* H.264 is patented in some countries; personal use here is on you.
