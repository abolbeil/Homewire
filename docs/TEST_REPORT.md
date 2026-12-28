# Test report, 26 December 2026

Everything below was measured on one Linux virtual machine with two CPU cores and no graphics card. The Windows programs ran under Wine 9. Version 0.1 also ran on the owner's real desktop and laptop, who reported it smooth; no numbers were taken there. Version 0.2 ran there too; its owner found that Task Manager ignored the laptop, which 0.3 addresses. Version 0.4 ran on them as well, over Wi-Fi with 8 ms delay. **Version 0.5 has not run on real computers yet.**

## New in version 0.5

| Checked | How |
|---|---|
| Mouse in games | A small Windows program that hides the pointer and puts it back to the middle, like a game. Moving 200 pixels right and back while pressing keys: before, the view flew off by thousands; now it moves 210 and returns to -5. Without Homewire it also moves 210 |
| Windows key, Alt+Tab, Ctrl+Shift+Esc, Windows+E, Alt+F4 reach the desktop in full screen | Pressed in the Windows viewer under Wine, before and after the key capture renewed itself |
| Light beside the desktop | Two network namespaces, the desktop app closed and opened again |
| Wake while reconnecting | The same; the signal was received and the picture continued |

**Not tested:** real games, a real Ctrl+Alt+Del screen, and key capture against the real Windows shell.

## New in version 0.3

| Checked | How |
|---|---|
| Caps Lock on the desktop follows the laptop, both ways | Typed between the Windows programs under Wine |
| A Ctrl key stuck at the desktop is released by the next click | The same |
| Clicks are not reported as ignored when they arrive | The same |
| The laptop is told why clicks are ignored | Automated test with a simulated reason |
| Opening the program twice leaves one copy | Windows program under Wine |

**Not tested, because only real Windows has it:** control of administrator windows, its switch and the copy in Program Files (the script was only checked for errors), minimising all windows, letting go of keys after Ctrl+Alt+Del, touch screens, and number pad digits.

Automated tests: 93, all passing.

## New in version 0.2

| Checked | How |
|---|---|
| Alt+Tab, Alt+F4, Ctrl+Shift+Esc and Ctrl+Alt+End arrive at the desktop; the Windows key too | Pressed in the Windows viewer under Wine, logged at the host |
| Nothing arrives while the laptop has control, and held keys are released | The same, and an automated test |
| Full screen takes control; Ctrl+Alt+Enter leaves it and returns | The same. Real full screen was not seen, because the test screen has no window manager |
| Signs disappear by themselves | Screenshots |
| The wake-up signal is correct and crosses a network | Received in another network namespace |
| The three wake-up steps, then connecting by itself | Two network namespaces, with the desktop app started late |
| Cable or waves in the house picture | All combinations as pictures. Not yet seen with real network cards |

**Not tested:** a real network card waking from sleep or shutdown, the **Set up** button for waking (its scripts were only checked for errors), and capture of the Windows key and Alt+Tab against the real Windows shell.

Automated tests of 0.2: 92, all passing, two complete runs in a row. A nine-minute soak: 6 disconnects, all 6 resumed; median picture delay 16 ms; one freeze over 1 s (1.1 s).

## Never confirmed on real computers

* GPU capture (DXGI Desktop Duplication) and GPU encoding (NVENC, AMF, Quick Sync through Media Foundation). They compile. The Check page tells which one is in use. If the GPU path fails, the host falls back to capture with the CPU encoder, and that fallback chain is also untested on real Windows.
* Firewall and private-network buttons, Restart as administrator, UAC and lock screen detection, several or rotated monitors.
* Receiving the search broadcast on real Windows. Typing the address is the way around it.
* Building with Microsoft's compiler. The programs were built with the GNU toolchain.

## Results of version 0.1

Automated tests: 81, all passing, two complete runs in a row on the final code. 20 of them run the real host and client against each other over a controllable link.

ThreadSanitizer: no data race in the 18 end-to-end tests that existed before pairing by digits, search and the apps were added. One known false report inside the async runtime (epoll) is suppressed. It was not repeated for the later code.

| Soak on a link that misbehaves on a schedule | 60 min, before the apps | 20 min, final code |
|---|---|---|
| Pictures checked, wrong | 134,582, none | 45,072, none |
| Frames dropped | 4 of 138,662 (0.003%) | 0 of 46,513 |
| Switches without a gap, next picture | 80, worst 0.24 s | 27, worst 0.65 s |
| Blackouts of 0.8 to 8 s | 59 | 20 |
| Reconnects that resumed | 39 of 39 | 13 of 13 |
| Picture after the link returned | median 0.13 s, worst 0.53 s | median 0.15 s, worst 0.54 s |
| Picture delay | median 17 ms, 95% under 70 ms | median 18 ms, 95% under 70 ms |
| Freezes over 1 s while the link was up | 10, longest 2.3 s | 6, longest 1.2 s |
| Memory, host and viewer together | level at 122 MB | 116 MB at the end |

"Frames dropped" leaves out pictures the host skipped before encoding because the link was full: 11,143 in the long run. They cost smoothness on bad links, nothing else.

Slowest phases of the long soak: 18 fps on Wi-Fi with 8% loss each way and 6 Mbit/s; 22 fps behind a 3 Mbit/s bottleneck.

| Pulling real (virtual) cables between network namespaces | |
|---|---|
| Ethernet out or in with Wi-Fi up, five rounds | 15 switches, no disconnect, no silence over 0.3 s |
| No link at all for 3 s | back 8 to 58 ms after the link returned |
| No link at all for 10 s | back within about a second |

| CPU of the laptop side, on this machine | |
|---|---|
| Viewer, 1080p at 60 fps, in a window | 19% of one core, 44 MB |
| Laptop app beside it | about 3% of one core |
| Desktop app while waiting | about 1% of one core |

40 forced reconnects left no open file and no thread behind.

## Checked by hand with the Windows programs under Wine

Pairing by digits, connecting, the live picture, mouse control from the laptop, dark and light mode, Disconnect, start at sign-in, the close question, and that closing the laptop app also closes the picture window. In the command-line versions also typing and both emergency stops.

Under Wine the viewer uses much more CPU than on Linux. An empty window made with the same library does too, so this points to Wine, but only a real laptop can confirm it.
