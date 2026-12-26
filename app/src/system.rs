//! Windows chores that used to need PowerShell: firewall, network type,
//! start at sign-in, administrator rights.

use anyhow::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub name: String,
    pub public: bool,
}

pub use imp::*;

/// Runs one of the chores that need administrator rights, when this program
/// was started again for that. Returns the exit code.
pub fn helper(args: &[String]) -> Option<i32> {
    let r = match args.first().map(String::as_str) {
        Some("--setup-firewall") => imp::write_firewall_rule(),
        Some("--trust-networks") => imp::make_networks_private(),
        _ => return None,
    };
    Some(i32::from(r.is_err()))
}

#[cfg(not(windows))]
mod imp {
    use super::{Network, Result};
    pub const SUPPORTED: bool = false;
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
    pub fn elevated() -> bool {
        false
    }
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
    use std::process::Command;

    use anyhow::{bail, ensure, Context};
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, ERROR_SUCCESS};
    use windows::Win32::Networking::NetworkListManager::{
        INetwork, INetworkListManager, NetworkListManager, NLM_ENUM_NETWORK_CONNECTED,
        NLM_NETWORK_CATEGORY_PRIVATE, NLM_NETWORK_CATEGORY_PUBLIC,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    use windows::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
    };
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, SW_HIDE, SW_SHOWNORMAL};

    use super::{Network, Result};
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
        let program = format!("program={}", exe()?);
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
    /// `false` when the user declined. With empty `args` it does not wait.
    pub fn run_elevated(args: &str) -> Result<bool> {
        let (file, params) = (HSTRING::from(exe()?), HSTRING::from(args));
        let wait = !args.is_empty() && !args.starts_with("--take-over");
        let mut i = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: if wait { SW_HIDE.0 } else { SW_SHOWNORMAL.0 },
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
            if wait {
                WaitForSingleObject(i.hProcess, INFINITE);
                GetExitCodeProcess(i.hProcess, &mut code)?;
            }
            CloseHandle(i.hProcess)?;
            if code != 0 {
                bail!("Windows did not accept the change");
            }
        }
        Ok(true)
    }

    pub fn elevated() -> bool {
        // SAFETY: no preconditions.
        unsafe { IsUserAnAdmin().as_bool() }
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
