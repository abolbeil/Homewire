# Homewire

See and control your Windows desktop from your laptop, anywhere in your home. Everything stays on your own network: no cloud, no account, no relay.

**[Download for Windows](https://github.com/abolbeil/Homewire/releases/latest)** (Homewire-Windows.zip)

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

## Is the desktop on?

A **green light** beside a desktop means Homewire runs there and you can connect. A hollow one means it does not answer: the desktop is off, asleep, or Homewire is closed. The light follows within about ten seconds.

## Updates

Once a day Homewire looks on GitHub for a newer version. When there is one, **Home** shows it, and **Update now** installs it and starts Homewire again. Nothing is installed without your click. Update both computers: the bottom left corner shows each version.

You can switch this off under **Settings > Check for updates every day**. **Check for updates** there looks at once, and the bottom left corner says whether you are up to date. The question to GitHub is the only thing Homewire ever sends outside your home; your screen, keyboard and mouse never leave it.

Versions before 0.4.0 cannot do this yet. Download the newest [release](https://github.com/abolbeil/Homewire/releases/latest) and replace the program on both computers. Your pairing and settings stay.

## Who has the keyboard

| You press on the laptop | What happens |
|---|---|
| `Ctrl+Alt+Enter` in full screen | Leaves full screen; keyboard and mouse control the laptop |
| `Ctrl+Alt+Enter` again, in the picture | Back to remote Windows, and to full screen if you came from there |
| `Ctrl+Alt+End` | Opens Task Manager on remote Windows |
| `Ctrl+Alt+Home` | Minimises all windows on remote Windows |

* **Full screen is full control.** Everything goes to remote Windows: Alt+Tab, the Windows key, `Ctrl+Shift+Esc` and the rest.
* **In a window** you choose. Shortcuts go to remote Windows unless you switch that off in **Settings**.
* A sign tells for two seconds who has control, then disappears.
* In **Settings** you can use the right Ctrl key or Scroll Lock instead of `Ctrl+Alt+Enter`.
* `Ctrl+Alt+Del` always opens on the laptop. Windows gives it to no program. `Windows+L` may also lock the laptop.

**`Ctrl+Alt+Del` pressed by mistake?** Press `Esc` to leave that screen. Homewire then reminds you of `Ctrl+Alt+End`.

## Games

Homewire captures the mouse by itself as soon as a game hides the pointer, and lets go when the game shows it again, for example in a menu. If a game keeps its pointer visible and the view still jumps, choose **Capture mouse** or press `Ctrl+Alt+Shift+M`. You can switch the automatic part off under **Settings > Capture the mouse in games**.

**Show speed in the picture**, also in Settings or with `Ctrl+Alt+Shift+S`, shows one small line such as `60 fps  8 ms  Wi-Fi`. It is the quick way to compare Wi-Fi with a cable: fewer milliseconds are better.

**Caps Lock and Num Lock** follow the laptop: what its lights show is what counts on remote Windows. A short sign shows each change.

## Task Manager and other administrator windows

Windows ignores clicks and keys from normal programs while Task Manager, an installer or another administrator window is in front. The picture goes on, but the laptop can do nothing.

* **For good:** in Homewire on the desktop, open **Settings** and switch on **Control administrator windows**. Windows asks once. Homewire then runs with administrator rights from its own folder in Program Files, where no other program can change it. From then on you can start it as before.
* **Right now:** press `Ctrl+Alt+Home` on the laptop. It minimises all windows on the desktop.

The laptop tells you when this happens and which program is the reason. Anyone who controls the desktop from a paired laptop can then also change its system settings, so keep the laptop locked when you leave it.

## Switching the desktop on from the laptop

1. The desktop needs a network cable. In its **Check** page, choose **Set up** beside waking and confirm the Windows question. This lets the network card wake the desktop. It also switches off Windows' fast startup, which gets in the way.
2. If it still does not wake after a shutdown, switch on "Wake on LAN" or "Power on by PCI-E" in the desktop's BIOS. The name differs by maker.
3. Pair the laptop, or open Homewire on both computers for a moment if they are paired already. The laptop then learns the desktop's network card.

From then on the laptop shows **Wake** beside the desktop, also while it says **Reconnecting** because the desktop went off. It shows three steps:

1. **Wake-up signal sent.** Network cards never answer this signal, so this alone proves nothing.
2. **The desktop is on.** Windows there answers. If its firewall stays silent, this step is skipped.
3. **Homewire answers there.** Now it surely worked, and the laptop connects by itself.

Waking from **sleep** is the easiest: Homewire is still running. After a full **shutdown**, someone must sign in at the desktop before Homewire starts. 

**Windows shows its sign-in page after sleep?** The laptop cannot show that page, so waking stops there, even for an account without a password. On the desktop, open **Check** and choose **Stop asking** beside "Windows asks you to sign in after sleep". The desktop then opens directly, and anyone in the room can use it after it wakes. **Ask again** brings the page back. It still appears when you locked the desktop yourself (`Windows+L`), so use **Start > Power > Sleep**.

## If Windows blocks the program

* **"Windows protected your PC"** (SmartScreen): choose **More info**, then **Run anyway**.
* **"Smart App Control blocked an app"**: Windows allows no exception for one program, and starting it from PowerShell or a .cmd file changes nothing. Either the program gets a code-signing certificate, or you switch Smart App Control off on that computer: **Windows Security > App & browser control > Smart App Control settings**. Off means Windows stops checking every program this way, not only this one. If Windows says it cannot be switched on again later, install all Windows updates before you decide.

## What the house tells you

The router is in the middle. A **cable** or **radio waves** lead to each computer, just as each one is really connected at that moment. The colour tells the state:

| Colour | Meaning |
|---|---|
| Grey, still | Not connected |
| Blue, moving | Ready, or connecting |
| Green, moving | Connected |
| Amber with a warning sign | Link lost; it reconnects by itself |
| Red with a lock | Blocked |

Daylight is light mode, night is dark mode. The button at the bottom left switches between automatic, light and dark.

## Good to know

* **Emergency stop.** On the desktop, `Ctrl+Alt+Shift+F12` blocks everything at once, from any program. On the laptop, `Ctrl+Alt+Shift+Q` leaves at once.
* **Moving around.** Leave Wi-Fi on while the cable is plugged in. Then pulling the cable is a switch without a break.
* **Moved the .exe?** The firewall rule names its place, so choose **Allow** again.
* **Clipboard** is off until both sides switch it on.
* **UAC questions, the lock screen and Ctrl+Alt+Del** cannot be seen or answered from the laptop. Windows hides them from every normal program.
* There is no sound, and one laptop connects at a time.

More: [docs/ADVANCED.md](docs/ADVANCED.md) for how it works, security, network tests and building. [docs/TEST_REPORT.md](docs/TEST_REPORT.md) for what was tested and what was not.

Homewire is open source under the [MIT license](LICENSE).

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg)](https://slint.dev)

The interface is made with [Slint](https://slint.dev) and the typeface Atkinson Hyperlegible Next (SIL Open Font License).
