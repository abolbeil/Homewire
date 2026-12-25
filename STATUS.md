# Status, 26 December 2026

Not finished. Do not treat this as the verified release yet.

## Done and tested (Linux VM, 2 cores, no GPU; Windows programs under Wine)
- Host, viewer, shared protocol, `hwnet` tool, setup scripts, README.
- 17 of 17 end-to-end tests passed, before the last change below. ThreadSanitizer run (16 tests, earlier code): 0 reports after suppressing one tokio/epoll false positive.
- 40 forced reconnects: no leaked files or threads.
- Real interface unplug test (network namespaces): 9 link moves without a disconnect, worst silence 800 ms; 3 s without any link: back 61 to 65 ms later; all 4 reconnects resumed the session.
- Viewer, 1080p at 60 fps in a real window: 19% of one core, 44 MB (this VM, not the laptop).
- Windows .exe files under Wine: GDI capture, mouse, keyboard, overlay, both kill switches.

## Last change (built, unit tests pass, 5.5 min soak ran)
Quality control no longer gets stuck at a low frame rate with the CPU encoder; a link change resets its upgrade delay.
The end-to-end tests, sanitizer, unplug test and Windows build have NOT been repeated since.

## Left to do
1. Check the last soak's open points: memory 78 -> 113 MB in 5.5 min (leak or warm-up?), open files 14 -> 28 (probably the test proxy), 10 fps on "bad wi-fi", one 718 ms delay reading, one 633 ms switch.
2. Repeat the end-to-end tests, sanitizer and unplug test.
3. Repeat the 60 min soak. The first was stopped at about 9 min because it exposed the frame rate bug.
4. Rebuild the Windows programs with `scripts/build_windows_from_linux.sh` (script itself not run yet) and repeat the Wine check.
5. Run `hwnet report` on a real log (written, not run yet).
6. Write `docs/TEST_REPORT.md` (the README links to it) and package the programs.

## Only possible on the real machines
- GPU capture (DXGI) and GPU encoding (NVENC/AMF/Quick Sync): compiles, has NEVER run. First check: `homewire-host probe`.
- UAC and lock screen handling, rotated and several monitors, native MSVC build, PowerShell scripts (syntax-checked only).
- Laptop CPU use, router benchmarks, live Ethernet/Wi-Fi switching.
