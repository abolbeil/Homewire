//! Windows chores that used to need PowerShell: firewall, network type,
//! start at sign-in, administrator rights.

use anyhow::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub name: String,
    pub public: bool,
}

/// Whether a laptop can switch this computer on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeStatus {
    pub cable: bool,
    /// The network card listens for the signal.
    pub card: bool,
    /// Windows' Fast Startup leaves most cards deaf after shutting down.
    pub fast_startup: bool,
}

pub use imp::*;

/// Runs one of the chores that need administrator rights, when this program
/// was started again for that. Returns the exit code.
pub fn helper(args: &[String]) -> Option<i32> {
    let r = match args.first().map(String::as_str) {
        Some("--setup-firewall") => imp::write_firewall_rule(),
        Some("--trust-networks") => imp::make_networks_private(),
        Some("--setup-wake") => imp::setup_wake(),
        Some("--no-sign-in") => imp::write_sign_in(false),
        Some("--sign-in") => imp::write_sign_in(true),
        Some("--full-control") => imp::install_full_control(args.get(1).map_or("", String::as_str)),
        Some("--no-full-control") => imp::remove_full_control(),
        _ => return None,
    };
    Some(i32::from(r.is_err()))
}

#[cfg(not(windows))]
mod imp {
    use super::{Network, Result, WakeStatus};
    pub const SUPPORTED: bool = false;
    pub fn wake_status() -> Option<WakeStatus> {
        None
    }
    pub fn setup_wake() -> Result<()> {
        Ok(())
    }
    pub fn sign_in_after_sleep() -> Option<bool> {
        None
    }
    pub fn write_sign_in(_: bool) -> Result<()> {
        Ok(())
    }
    pub fn ask_sign_in(_: bool) -> Result<bool> {
        Ok(false)
    }
    pub fn firewall_ok() -> bool {
        true
    }
    pub fn write_firewall_rule() -> Result<()> {
        Ok(())
    }
    pub fn networks() -> Vec<Network> {
        Vec::new()
    }
    pub fn make_networks_private() -> Result<()> {
        Ok(())
    }
    pub fn run_elevated(_: &str) -> Result<bool> {
        Ok(false)
    }
    pub fn may_come_forward(_: u32) {}
    pub fn elevated() -> bool {
        false
    }
    pub fn full_control() -> bool {
        false
    }
    pub fn has_full_control() -> bool {
        false
    }
    pub fn newer_than_installed() -> bool {
        false
    }
    pub fn note_version() {}
    pub fn install_full_control(_: &str) -> Result<()> {
        Ok(())
    }
    pub fn remove_full_control() -> Result<()> {
        Ok(())
    }
    pub fn start_with_full_control() -> bool {
        false
    }
    pub fn user() -> String {
        String::new()
    }
    pub fn only_copy(_: &str, _: bool) -> bool {
        true
    }
    pub fn move_autostart_here() {}
    pub fn autostart() -> bool {
        false
    }
    pub fn set_autostart(_: bool) -> Result<()> {
        Ok(())
    }
    pub fn message_box(_: &str, _: &str) {}
    pub fn open_folder(p: &std::path::Path) {
        let _ = std::process::Command::new("xdg-open").arg(p).spawn();
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;

    use anyhow::{bail, ensure, Context};
    use windows::core::{w, GUID, HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_CANCELLED, ERROR_SUCCESS, HANDLE, HLOCAL};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::Networking::NetworkListManager::{
        INetwork, INetworkListManager, NetworkListManager, NLM_ENUM_NETWORK_CONNECTED,
        NLM_NETWORK_CATEGORY_PRIVATE, NLM_NETWORK_CATEGORY_PUBLIC,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};
    use windows::Win32::System::Power::{
        GetPwrCapabilities, PowerGetActiveScheme, PowerReadACValueIndex, SYSTEM_POWER_CAPABILITIES,
    };
    use windows::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_DWORD,
        RRF_RT_REG_SZ,
    };
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, TerminateProcess,
        WaitForSingleObject, INFINITE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_ProgramFiles, IsUserAnAdmin, SHGetKnownFolderPath, ShellExecuteExW, KF_FLAG_DEFAULT, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetWindowThreadProcessId, IsIconic, MessageBoxW, SetForegroundWindow, ShowWindow, MB_ICONERROR,
        MB_OK, SW_HIDE, SW_RESTORE,
    };

    use super::{Network, Result, WakeStatus};
    use homewire_proto::{DEFAULT_FIND_PORT, DEFAULT_PAIR_PORT, DEFAULT_PORT};

    pub const SUPPORTED: bool = true;
    const RULE: &str = "Homewire";
    const NO_WINDOW: u32 = 0x0800_0000;
    const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const RUN_NAME: PCWSTR = w!("Homewire Host");

    fn exe() -> Result<String> {
        Ok(std::env::current_exe()?.to_string_lossy().into_owned())
    }

    fn netsh(args: &[&str]) -> Result<(bool, String)> {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let o = Command::new(format!("{root}\\System32\\netsh.exe"))
            .args(["advfirewall", "firewall"])
            .args(args)
            .creation_flags(NO_WINDOW)
            .output()
            .context("cannot start netsh")?;
        Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned()))
    }

    /// Our rule exists and names this very file: moving the program breaks it.
    pub fn firewall_ok() -> bool {
        let Ok(exe) = exe() else { return false };
        netsh(&["show", "rule", &format!("name={RULE}"), "verbose"])
            .is_ok_and(|(ok, text)| ok && text.to_lowercase().contains(&exe.to_lowercase()))
    }

    pub fn write_firewall_rule() -> Result<()> {
        firewall_rule_for(&exe()?)
    }

    fn firewall_rule_for(exe: &str) -> Result<()> {
        let program = format!("program={exe}");
        // Closing Windows' own firewall question leaves a blocking rule behind,
        // and that would win over ours.
        netsh(&["delete", "rule", "name=all", &program])?;
        netsh(&["delete", "rule", &format!("name={RULE}")])?;
        let ports = format!("localport={DEFAULT_PORT},{DEFAULT_PAIR_PORT},{DEFAULT_FIND_PORT}");
        let (ok, text) = netsh(&[
            "add", "rule", &format!("name={RULE}"), "dir=in", "action=allow", "protocol=UDP", &ports,
            &program, "remoteip=localsubnet", "profile=private,domain",
        ])?;
        ensure!(ok, "Windows refused the firewall rule: {}", text.trim());
        Ok(())
    }

    /// Wired cards that are plugged in, shared by both scripts below.
    const CARDS: &str = "$ErrorActionPreference='Stop'; $cards=@(Get-NetAdapter -Physical | Where-Object { $_.Status -eq 'Up' -and $_.MediaType -eq '802.3' });";

    fn powershell(script: &str) -> Result<(bool, String)> {
        powershell_with(script, &[])
    }

    /// Values go through the environment, so no quoting can go wrong.
    fn powershell_with(script: &str, vars: &[(&str, &str)]) -> Result<(bool, String)> {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let o = Command::new(format!("{root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .envs(vars.iter().copied())
            .creation_flags(NO_WINDOW)
            .output()
            .context("cannot start PowerShell")?;
        Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned()))
    }

    pub fn wake_status() -> Option<WakeStatus> {
        let (ok, text) = powershell(&format!(
            "{CARDS} 'cards={{0}}' -f $cards.Count; \
             $on=@($cards | Where-Object {{ (Get-NetAdapterPowerManagement -Name ([WildcardPattern]::Escape($_.Name))).WakeOnMagicPacket -eq 'Enabled' }}); \
             'on={{0}}' -f $on.Count; \
             'fast={{0}}' -f (Get-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Power' -Name HiberbootEnabled -ErrorAction SilentlyContinue).HiberbootEnabled"
        ))
        .ok()?;
        let n = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key)?.parse::<u32>().ok()).unwrap_or(0);
        ok.then(|| WakeStatus { cable: n("cards=") > 0, card: n("on=") > 0, fast_startup: n("fast=") > 0 })
    }

    pub fn setup_wake() -> Result<()> {
        let (ok, text) = powershell(&format!(
            "{CARDS} if ($cards.Count -eq 0) {{ exit 2 }}; \
             foreach ($c in $cards) {{ \
               Set-NetAdapterPowerManagement -Name ([WildcardPattern]::Escape($c.Name)) -WakeOnMagicPacket Enabled; \
               & \"$env:SystemRoot\\System32\\powercfg.exe\" /deviceenablewake $c.InterfaceDescription | Out-Null \
             }}; \
             Set-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Power' -Name HiberbootEnabled -Value 0; exit 0"
        ))?;
        ensure!(ok, "the network card did not accept the setting: {}", text.trim());
        Ok(())
    }

    // "Require sign-in after sleep" lives in two places: the power plan, and,
    // for computers with Modern Standby, a delay in the user's own settings.
    const NO_SUBGROUP: GUID = GUID::from_u128(0xfea3413e_7e05_4911_9a71_700331f1c294);
    const CONSOLE_LOCK: GUID = GUID::from_u128(0x0e796bdb_100d_47d6_a2d5_f7d2daa51f51);
    const DESKTOP_KEY: PCWSTR = w!("Control Panel\\Desktop");
    const LOCK_DELAY: PCWSTR = w!("DelayLockInterval");
    const NEVER: u32 = u32::MAX;

    fn modern_standby() -> bool {
        let mut c = SYSTEM_POWER_CAPABILITIES::default();
        // SAFETY: `c` is live.
        unsafe { GetPwrCapabilities(&mut c) && c.AoAc }
    }

    /// What the power plan in use says.
    pub(super) fn plan_asks() -> Option<bool> {
        let mut plan = std::ptr::null_mut();
        let mut lock = 0u32;
        // SAFETY: the plan is freed once, as documented; the rest is live.
        let r = unsafe {
            PowerGetActiveScheme(None, &mut plan).ok().ok()?;
            let r = PowerReadACValueIndex(None, Some(plan), Some(&NO_SUBGROUP), Some(&CONSOLE_LOCK), &mut lock);
            let _ = LocalFree(Some(HLOCAL(plan.cast())));
            r
        };
        (r == ERROR_SUCCESS).then_some(lock != 0)
    }

    /// Whether Windows shows its sign-in page after sleep. `None` when it
    /// does not say.
    pub fn sign_in_after_sleep() -> Option<bool> {
        let asks = plan_asks()?;
        if asks || !modern_standby() {
            return Some(asks);
        }
        let (mut delay, mut n) = (0u32, 4u32);
        // SAFETY: `n` is the size of `delay`.
        let r = unsafe {
            let to = std::ptr::from_mut(&mut delay).cast();
            RegGetValueW(HKEY_CURRENT_USER, DESKTOP_KEY, LOCK_DELAY, RRF_RT_REG_DWORD, None, Some(to), Some(&mut n))
        };
        Some(r != ERROR_SUCCESS || delay != NEVER)
    }

    /// The part that needs administrator rights.
    pub fn write_sign_in(ask: bool) -> Result<()> {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let run = |args: &[&str]| -> Result<()> {
            let o = Command::new(format!("{root}\\System32\\powercfg.exe")).args(args).creation_flags(NO_WINDOW).output()?;
            ensure!(o.status.success(), "powercfg refused {}", args[0]);
            Ok(())
        };
        let v = if ask { "1" } else { "0" };
        for how in ["/SETACVALUEINDEX", "/SETDCVALUEINDEX"] {
            run(&[how, "SCHEME_CURRENT", "SUB_NONE", "CONSOLELOCK", v])?;
        }
        run(&["/SETACTIVE", "SCHEME_CURRENT"])
    }

    /// Switches the sign-in page after sleep on or off. `false` when the user
    /// declined.
    pub fn ask_sign_in(ask: bool) -> Result<bool> {
        if !run_elevated(if ask { "--sign-in" } else { "--no-sign-in" })? {
            return Ok(false);
        }
        // Written here and not by the helper, which may run as another user.
        let delay = if ask { 0 } else { NEVER };
        // SAFETY: `delay` is live and four bytes long.
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, DESKTOP_KEY, LOCK_DELAY, REG_DWORD.0, Some(std::ptr::from_ref(&delay).cast()), 4)
                .ok()
                .context("cannot change the sign-in setting")?;
        }
        ensure!(sign_in_after_sleep() != Some(!ask), "another rule on this computer decides about the sign-in page");
        Ok(true)
    }

    fn connected() -> Result<Vec<INetwork>> {
        // SAFETY: COM calls with live parameters.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let m: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)?;
            let e = m.GetNetworks(NLM_ENUM_NETWORK_CONNECTED)?;
            let mut v = Vec::new();
            loop {
                let mut n = [None];
                let mut got = 0;
                if e.Next(&mut n, Some(&mut got)).is_err() || got == 0 {
                    return Ok(v);
                }
                v.extend(n[0].take());
            }
        }
    }

    pub fn networks() -> Vec<Network> {
        let list = connected().unwrap_or_default();
        list.iter()
            .filter_map(|n| {
                // SAFETY: COM calls on live objects.
                unsafe {
                    Some(Network {
                        name: n.GetName().ok()?.to_string(),
                        public: n.GetCategory().ok()? == NLM_NETWORK_CATEGORY_PUBLIC,
                    })
                }
            })
            .collect()
    }

    pub fn make_networks_private() -> Result<()> {
        for n in connected()? {
            // SAFETY: COM calls on live objects.
            unsafe {
                if n.GetCategory()? == NLM_NETWORK_CATEGORY_PUBLIC {
                    n.SetCategory(NLM_NETWORK_CATEGORY_PRIVATE)?;
                }
            }
        }
        Ok(())
    }

    /// Starts this program again with administrator rights and waits for it.
    /// `false` when the user declined.
    pub fn run_elevated(args: &str) -> Result<bool> {
        let (file, params) = (HSTRING::from(exe()?), HSTRING::from(args));
        let mut i = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // SAFETY: the strings outlive the call; the handle is closed once.
        unsafe {
            if let Err(e) = ShellExecuteExW(&mut i) {
                if e.code() == ERROR_CANCELLED.to_hresult() {
                    return Ok(false);
                }
                return Err(e.into());
            }
            if i.hProcess.is_invalid() {
                return Ok(true);
            }
            let mut code = 0;
            WaitForSingleObject(i.hProcess, INFINITE);
            GetExitCodeProcess(i.hProcess, &mut code)?;
            CloseHandle(i.hProcess)?;
            if code != 0 {
                bail!("Windows did not accept the change");
            }
        }
        Ok(true)
    }

    /// Windows lets only the program in front bring a window forward, unless
    /// that program allows another one to.
    pub fn may_come_forward(process: u32) {
        // SAFETY: no preconditions.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(process) };
    }
    pub fn elevated() -> bool {
        // SAFETY: no preconditions.
        unsafe { IsUserAnAdmin().as_bool() }
    }

    // Full control: Windows lets only programs with administrator rights send
    // clicks to Task Manager and the like. A scheduled task starts such a copy
    // without a question each time. That copy must live where only
    // administrators can change it, or any program could swap it for another.
    const TASK: &str = "Homewire Host";
    const VERSION_FILE: &str = "version.txt";

    fn install_dir() -> Result<PathBuf> {
        // Asked from Windows, not from the environment, which anyone can set.
        // SAFETY: the string is copied, then freed as documented.
        unsafe {
            let p = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)?;
            let s = p.to_string();
            CoTaskMemFree(Some(p.0.cast()));
            Ok(PathBuf::from(s?).join("Homewire"))
        }
    }

    fn installed_exe() -> Result<PathBuf> {
        Ok(install_dir()?.join("HomewireHost.exe"))
    }

    fn task(args: &[&str]) -> bool {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        Command::new(format!("{root}\\System32\\schtasks.exe"))
            .args(args)
            .args(["/TN", TASK])
            .creation_flags(NO_WINDOW)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    pub fn full_control() -> bool {
        installed_exe().is_ok_and(|p| p.exists()) && task(&["/Query"])
    }

    /// This is the installed copy, and it has its rights.
    pub fn has_full_control() -> bool {
        elevated() && matches!((installed_exe(), std::env::current_exe()), (Ok(a), Ok(b)) if a == b)
    }

    /// Keeps the installed copy's version right after it updated itself.
    pub fn note_version() {
        if has_full_control() {
            let _ = install_dir().map(|d| std::fs::write(d.join(VERSION_FILE), env!("CARGO_PKG_VERSION")));
        }
    }

    pub fn newer_than_installed() -> bool {
        let parse = |s: &str| s.trim().split('.').map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
        let old = install_dir().and_then(|d| Ok(std::fs::read_to_string(d.join(VERSION_FILE))?)).unwrap_or_default();
        parse(env!("CARGO_PKG_VERSION")) > parse(&old)
    }

    pub fn user() -> String {
        let v = |k| std::env::var(k).unwrap_or_default();
        format!("{}\\{}", v("USERDOMAIN"), v("USERNAME"))
    }

    pub fn install_full_control(user: &str) -> Result<()> {
        ensure!(!user.is_empty(), "no user given");
        let (dir, to, from) = (install_dir()?, installed_exe()?, std::env::current_exe()?);
        std::fs::create_dir_all(&dir)?;
        if from != to {
            task(&["/End"]);
            // A program that still runs cannot be overwritten, but renamed.
            let old = dir.join("HomewireHost.old.exe");
            let _ = std::fs::remove_file(&old);
            if to.exists() {
                std::fs::rename(&to, &old).context("cannot replace the installed copy")?;
            }
            std::fs::copy(&from, &to).context("cannot copy Homewire to Program Files")?;
        }
        std::fs::write(dir.join(VERSION_FILE), env!("CARGO_PKG_VERSION"))?;
        let to = to.to_string_lossy().into_owned();
        // Tasks run at low priority unless told otherwise.
        let (ok, text) = powershell_with(
            "$ErrorActionPreference='Stop'; \
             $a=New-ScheduledTaskAction -Execute $env:HW_EXE -Argument '--full'; \
             $p=New-ScheduledTaskPrincipal -UserId $env:HW_USER -LogonType Interactive -RunLevel Highest; \
             $s=New-ScheduledTaskSettingsSet -MultipleInstances Parallel -Priority 4 -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries; \
             Register-ScheduledTask -TaskName $env:HW_TASK -Action $a -Principal $p -Settings $s -Force | Out-Null; exit 0",
            &[("HW_EXE", &to), ("HW_USER", user), ("HW_TASK", TASK)],
        )?;
        ensure!(ok, "Windows refused the task: {}", text.trim());
        firewall_rule_for(&to)
    }

    pub fn remove_full_control() -> Result<()> {
        ensure!(task(&["/Delete", "/F"]), "Windows did not remove the task");
        // The copy stays, because it may be running and start at sign-in.
        Ok(())
    }

    pub fn start_with_full_control() -> bool {
        task(&["/Run"])
    }

    /// True when this program should go on. When another copy is open, it is
    /// brought to the front instead; but a copy with more rights, or one that
    /// was asked to `replace`, takes its place.
    pub fn only_copy(title: &str, replace: bool) -> bool {
        // SAFETY: strings outlive the calls; the process handle is closed once.
        unsafe {
            let Ok(w) = FindWindowW(None, &HSTRING::from(title)) else { return true };
            let mut pid = 0;
            GetWindowThreadProcessId(w, Some(&mut pid));
            if pid == 0 || pid == std::process::id() {
                return true;
            }
            let p = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
            if let Ok(p) = p {
                let mut path = [0u16; 1024];
                let mut n = path.len() as u32;
                let ours = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut n).is_ok()
                    && String::from_utf16_lossy(&path[..n as usize]).to_lowercase().contains("homewire");
                let weaker = elevated() && !process_elevated(p);
                let gone = ours && (replace || weaker) && TerminateProcess(p, 0).is_ok() && {
                    WaitForSingleObject(p, 5000);
                    true
                };
                let _ = CloseHandle(p);
                if gone || !ours {
                    return true;
                }
            }
            if IsIconic(w).as_bool() {
                let _ = ShowWindow(w, SW_RESTORE);
            }
            let _ = SetForegroundWindow(w);
            false
        }
    }

    unsafe fn process_elevated(p: HANDLE) -> bool {
        // SAFETY: `e` is live and its size is given; the token is closed once.
        unsafe {
            let mut t = HANDLE::default();
            if OpenProcessToken(p, TOKEN_QUERY, &mut t).is_err() {
                return true;
            }
            let mut e = TOKEN_ELEVATION::default();
            let mut n = 0;
            let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
            let r = GetTokenInformation(t, TokenElevation, Some(std::ptr::from_mut(&mut e).cast()), size, &mut n);
            let _ = CloseHandle(t);
            r.is_ok() && e.TokenIsElevated != 0
        }
    }

    /// Start at sign-in keeps working when the program has a new place.
    pub fn move_autostart_here() {
        let mut n = 0;
        // SAFETY: only asks for the size.
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, None, Some(&mut n)) };
        if r == ERROR_SUCCESS && !autostart() {
            let _ = set_autostart(true);
        }
    }

    fn command_line() -> Result<Vec<u16>> {
        Ok(format!("\"{}\" --background\0", exe()?).encode_utf16().collect())
    }

    /// Only true when the entry starts this very file.
    pub fn autostart() -> bool {
        let Ok(want) = command_line() else { return false };
        let mut b = vec![0u16; 2048];
        let mut n = (b.len() * 2) as u32;
        // SAFETY: `n` is the size of `b` in bytes.
        let r = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, Some(b.as_mut_ptr().cast()), Some(&mut n))
        };
        r == ERROR_SUCCESS && b[..(n as usize / 2).min(b.len())] == want[..]
    }

    pub fn set_autostart(on: bool) -> Result<()> {
        // SAFETY: `v` is live and its size is given in bytes.
        unsafe {
            if on {
                let v = command_line()?;
                RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, REG_SZ.0, Some(v.as_ptr().cast()), (v.len() * 2) as u32)
                    .ok()
                    .context("cannot change the start-up list")?;
            } else {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME);
            }
        }
        Ok(())
    }

    pub fn message_box(title: &str, text: &str) {
        // SAFETY: both strings outlive the call.
        unsafe {
            MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), MB_OK | MB_ICONERROR);
        }
    }

    pub fn open_folder(p: &std::path::Path) {
        let _ = Command::new("explorer.exe").arg(p).spawn();
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{imp::plan_asks, *};

    /// Changes this computer's settings, so only on GitHub's throwaway
    /// Windows, where programs already have administrator rights.
    #[test]
    fn sign_in_page_goes_and_comes_back() {
        if std::env::var_os("GITHUB_ACTIONS").is_none() {
            return;
        }
        let before = sign_in_after_sleep();
        println!("sign-in after sleep: {before:?}");
        assert!(before.is_some(), "Windows did not say whether it asks");
        for ask in [false, true, false] {
            write_sign_in(ask).unwrap();
            let lock = plan_asks().unwrap();
            println!("asked for {ask}, Windows says {lock}");
            assert_eq!(lock, ask);
        }
    }
}
