# Homewire

See and control your Windows desktop from your laptop, anywhere in your home. Everything stays on your own network: no cloud, no account, no relay.

## Start

**On the desktop**

1. Put `HomewireHost.exe` in a folder where it can stay, and open it. It starts sharing by itself.
2. Open **Check**. If the firewall line is amber, choose **Allow** and confirm the Windows question. If Windows calls your home network public, choose **Make private**.
3. Choose **Check now**. It should say that your graphics card makes the video.

**On the laptop**

1. Open `HomewireClient.exe` and choose **Add a desktop**.
2. On the desktop, choose **Pair a laptop**. The desktop appears on the laptop; choose **Pair**.
3. Both screens show six digits. If they are the same, choose **They match** on both.

From then on: open both, choose **Connect**.

Windows may warn once that the programs are from an unknown publisher, because they are not signed: **More info**, then **Run anyway**.

## What the house tells you

| Wire | Meaning |
|---|---|
| Grey, unplugged | Not connected |
| Blue, moving | Ready, or connecting |
| Green and yellow, moving | Connected |
| Amber, broken | Link lost; it reconnects by itself |
| Red with a lock | Blocked |

Daylight is light mode, night is dark mode. The button at the bottom left switches between automatic, light and dark.

## Good to know

* **Emergency stop.** On the desktop, `Ctrl+Alt+Shift+F12` blocks everything at once, from any program. On the laptop, `Ctrl+Alt+Shift+Q` leaves at once.
* **Moving around.** Leave Wi-Fi on while the cable is plugged in. Then pulling the cable is a switch without a break.
* **Moved the .exe?** The firewall rule names its place, so choose **Allow** again.
* **Clipboard** is off until both sides switch it on.
* **UAC questions, the lock screen and Ctrl+Alt+Del** cannot be seen or answered from the laptop. Windows hides them from every normal program.
* **Programs that run as administrator** ignore the laptop's mouse and keyboard unless you choose **Restart as administrator** in the desktop's settings.
* There is no sound, and one laptop connects at a time.

More: [docs/ADVANCED.md](docs/ADVANCED.md) for how it works, security, network tests and building. [docs/TEST_REPORT.md](docs/TEST_REPORT.md) for what was tested and what was not.

The interface is made with [Slint](https://slint.dev) and the typeface Atkinson Hyperlegible Next (SIL Open Font License).
