//! End-to-end behaviour of the real host and client over a controllable link.

use std::sync::Arc;
use std::time::{Duration, Instant};

use homewire_client::shared::Command;
use homewire_host::pair::Pairing;
use homewire_host::soft::{Injected, TestPlatform};
use homewire_netlab::impair::Impairment;
use homewire_netlab::rig::{temp_dir, wait, Client, Rig};
use homewire_proto::identity::{Identity, PairCode, TrustStore};
use homewire_proto::wire::{Button, Scan};
use tokio::time::sleep;

const S: Duration = Duration::from_secs(1);
const MS: Duration = Duration::from_millis(1);
const A: Scan = Scan { code: 0x1e, ext: false };

fn small() -> TestPlatform {
    TestPlatform::new(640, 360)
}
async fn rig() -> Rig {
    Rig::new(small(), |_| {}).await.unwrap()
}
async fn flowing(c: &Client, n: u64) -> Duration {
    let from = c.stamps().0;
    match wait("pictures", S * 10, || c.stamps().0 >= from + n).await {
        Ok(d) => d,
        Err(e) => panic!("{e}\n{:#?}\n{:#?}", c.sample(), c.s.events.last(12)),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_correct_pictures_and_reports_telemetry() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 60).await;
    sleep(S).await;
    let x = c.sample();
    assert_eq!(x.state, "connected");
    assert_eq!(x.link_type, "Loopback");
    assert!(x.decode_fps > 10.0 && x.encode_fps > 10.0, "{x:?}");
    assert!(x.recv_mbps > 0.1 && x.rtt_ms < 50.0 && x.latency_ms < 300.0, "{x:?}");
    assert_eq!(c.stamps().1, 0);
    assert_eq!(x.frames_dropped, 0);
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_and_impostors_are_refused() {
    let r = rig().await;
    let stranger = r.client_as(Identity::generate("x").unwrap(), r.host_fp);
    sleep(S).await;
    assert_eq!(stranger.stamps().0, 0);
    assert!(stranger.sample().last_disconnect.contains("does not trust"), "{:?}", stranger.sample().last_disconnect);
    stranger.quit().await.unwrap();

    let wrong_pin = Identity::generate("y").unwrap().fingerprint();
    let fooled = r.client_as(r.client_id.clone(), wrong_pin);
    let e = tokio::time::timeout(S * 8, fooled.task).await.unwrap().unwrap();
    assert!(e.is_err());
    assert_eq!(fooled.s.n.frames.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_client_ends_its_session() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 5).await;
    TrustStore::new(&r.cfg.dir).remove(&r.client_id.fingerprint()).unwrap();
    wait("revocation", S * 4, || c.sample().last_disconnect.contains("allowlist")).await.unwrap();
    sleep(MS * 200).await; // pictures already received are still decoded
    let n = c.stamps().0;
    sleep(S * 3).await;
    assert_eq!(c.stamps().0, n);
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_works_once_and_rejects_wrong_codes() {
    let (hd, cd) = (temp_dir("ph"), temp_dir("pc"));
    let (h, _) = Identity::load_or_create(&hd, "h").unwrap();
    let (c, _) = Identity::load_or_create(&cd, "c").unwrap();
    let (ht, ct) = (TrustStore::new(&hd), TrustStore::new(&cd));
    let p = Pairing::open(&h, &["127.0.0.1:0".parse().unwrap()]).unwrap();
    let (code, at) = (p.code.clone(), p.addrs()[0]);
    let run = {
        let ht = ht.clone();
        tokio::spawn(async move { p.run(&ht, "desk", S * 20).await })
    };
    let bad = PairCode { secret: [0; 16], ..code.clone() };
    assert!(homewire_client::pair::pair(&c, &ct, &bad, at, "lap").await.is_err());
    assert!(ht.list().is_empty() && ct.list().is_empty());
    let other = PairCode { host: c.fingerprint(), ..code.clone() };
    assert!(homewire_client::pair::pair(&c, &ct, &other, at, "lap").await.is_err());
    assert_eq!(homewire_client::pair::pair(&c, &ct, &code, at, "lap").await.unwrap(), "desk");
    let (fp, name) = run.await.unwrap().unwrap();
    assert_eq!((fp, name.as_str()), (c.fingerprint(), "lap"));
    assert!(ht.contains(&c.fingerprint()) && ct.contains(&h.fingerprint()));
    assert!(homewire_client::pair::pair(&c, &ct, &code, at, "lap").await.is_err(), "code must be single-use");
    std::fs::remove_dir_all(hd).unwrap();
    std::fs::remove_dir_all(cd).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn comparing_digits_pairs_only_when_both_agree() {
    use homewire_host::pair::{compare, CompareEvent};
    let (hd, cd) = (temp_dir("ch"), temp_dir("cc"));
    let (h, _) = Identity::load_or_create(&hd, "h").unwrap();
    let (c, _) = Identity::load_or_create(&cd, "c").unwrap();
    let (ht, ct) = (TrustStore::new(&hd), TrustStore::new(&cd));
    let at: std::net::SocketAddr = "127.0.0.1:47971".parse().unwrap();
    let (etx, mut erx) = tokio::sync::mpsc::channel(8);
    let (dtx, drx) = tokio::sync::mpsc::channel(8);
    let host = {
        let (h, ht) = (h.clone(), ht.clone());
        tokio::spawn(async move { compare(&h, &[at], &ht, "desk", S * 30, etx, drx).await })
    };
    sleep(MS * 200).await;
    for (laptop_says, desktop_says) in [(false, true), (true, false), (true, true)] {
        let (stx, srx) = tokio::sync::oneshot::channel();
        let (atx, arx) = tokio::sync::oneshot::channel();
        let task = {
            let (c, ct) = (c.clone(), ct.clone());
            tokio::spawn(async move {
                homewire_client::pair::compare(&c, &ct, at, "lap", |n, d| { let _ = stx.send((n, d)); }, arx).await
            })
        };
        let (name, digits) = srx.await.unwrap();
        assert_eq!(name, "desk");
        assert_eq!(erx.recv().await.unwrap(), CompareEvent::Show { name: "lap".into(), digits });
        let _ = atx.send(laptop_says);
        dtx.send(desktop_says).await.unwrap();
        let got = task.await.unwrap().unwrap_or(None);
        let both = laptop_says && desktop_says;
        assert_eq!(got.is_some(), both);
        let want = if both { CompareEvent::Paired { name: "lap".into() } } else { CompareEvent::Withdrawn };
        assert_eq!(erx.recv().await.unwrap(), want);
        assert_eq!((ht.contains(&c.fingerprint()), ct.contains(&h.fingerprint())), (both, both));
    }
    host.await.unwrap().unwrap();
    std::fs::remove_dir_all(hd).unwrap();
    std::fs::remove_dir_all(cd).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn address_change_does_not_disconnect() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 20).await;
    for _ in 0..5 {
        r.proxy.change_address();
        let d = flowing(&c, 3).await;
        assert!(d < S, "{d:?}");
        sleep(MS * 300).await;
    }
    let x = c.sample();
    assert_eq!((x.disconnects, x.frames_dropped), (0, 0), "{:#?}", c.s.events.last(20).iter().map(|e| e.text.clone()).collect::<Vec<_>>());
    assert_eq!(c.stamps().1, 0);
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn blackout_reconnects_and_resumes_the_session() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 20).await;
    let _ = c.cmd.send(Command::LockTier(Some(3)));
    for down in [2, 5] {
        r.proxy.set(Impairment { down: true, ..Default::default() });
        sleep(S * down).await;
        assert_ne!(c.sample().state, "connected");
        r.proxy.set(Impairment::default());
        let d = flowing(&c, 1).await;
        println!("recovered {d:?} after a {down} s blackout");
        assert!(d < S * 3, "{d:?}");
    }
    sleep(S).await;
    let x = c.sample();
    assert_eq!((x.disconnects, x.resumed), (2, 2));
    assert_eq!(r.host.as_ref().unwrap().resumed(), 2);
    assert_eq!(x.tier, 3, "the chosen quality survives a reconnect");
    assert_eq!(c.stamps().1, 0);
    assert!(x.last_reconnect_ms > 0.0 && x.last_outage_ms > 4000.0, "{x:?}");
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outage_does_not_lower_quality() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 60).await;
    let before = c.sample().tier;
    r.proxy.set(Impairment { down: true, ..Default::default() });
    sleep(S * 4).await;
    r.proxy.set(Impairment::default());
    flowing(&c, 3).await;
    sleep(MS * 400).await;
    assert!(c.sample().tier <= before + 1, "{before} -> {}", c.sample().tier);
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn held_keys_are_released_when_the_link_dies() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 5).await;
    c.s.input.key(A, true);
    let seen = r.platform.injected.clone();
    wait("press", S * 2, || seen.0.lock().contains(&Injected::Key(A, true))).await.unwrap();
    r.proxy.set(Impairment { down: true, ..Default::default() });
    let d = wait("release", S * 4, || seen.0.lock().contains(&Injected::Key(A, false))).await.unwrap();
    assert!(d < MS * 2500, "{d:?}");
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn input_is_exact_under_heavy_loss() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 5).await;
    r.proxy.set(Impairment { loss: 10.0, delay_ms: 5.0, jitter_ms: 10.0, ..Default::default() });
    r.platform.injected.take();
    let mut want = Vec::new();
    for i in 0..200u32 {
        c.s.input.move_rel(3, -1);
        let k = Scan { code: 2 + (i / 2 % 40) as u8, ext: false };
        c.s.input.key(k, i % 2 == 0);
        want.push(Injected::Key(k, i % 2 == 0));
        sleep(MS * 5).await;
    }
    let got = || r.platform.injected.0.lock().clone();
    let sum = || got().iter().fold((0, 0), |a, i| if let Injected::Rel(x, y) = i { (a.0 + x, a.1 + y) } else { a });
    wait("all input", S * 5, || sum() == (600, -200) && got().iter().filter(|i| matches!(i, Injected::Key(..))).count() == 200)
        .await
        .unwrap_or_else(|e| panic!("{e}: moved {:?}", sum()));
    let keys: Vec<_> = got().into_iter().filter(|i| matches!(i, Injected::Key(..))).collect();
    assert_eq!(keys, want);
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn both_kill_switches_work() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 5).await;
    c.s.input.button(Button::Left, true);
    sleep(MS * 200).await;
    let h = r.host.as_ref().unwrap();
    let t = Instant::now();
    h.set_locked(true);
    wait("kick", S, || c.sample().last_disconnect.contains("kill switch")).await.unwrap();
    assert!(t.elapsed() < MS * 500, "{:?}", t.elapsed());
    wait("release", S, || r.platform.injected.0.lock().contains(&Injected::Button(Button::Left, false))).await.unwrap();
    sleep(MS * 200).await;
    let n = c.stamps().0;
    sleep(S * 3).await;
    assert_eq!(c.stamps().0, n, "locked host must not send pictures");
    h.set_locked(false);
    flowing(&c, 3).await;
    let _ = c.cmd.send(Command::Quit(true));
    tokio::time::timeout(S, c.task).await.expect("panic must be immediate").unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ending_a_session_at_the_desktop_is_final() {
    let r = rig().await;
    let h = r.host.as_ref().unwrap();
    let c = r.client();
    flowing(&c, 5).await;
    assert_eq!(h.peer().unwrap().name, "test client");
    r.proxy.set(Impairment { down: true, ..Default::default() });
    wait("away", S * 6, || h.peer().is_none()).await.unwrap();
    assert_eq!(h.waiting_for().as_deref(), Some("test client"));
    r.proxy.set(Impairment::default());
    flowing(&c, 5).await;
    assert!(h.waiting_for().is_none());
    h.disconnect();
    let e = tokio::time::timeout(S * 2, c.task).await.unwrap().unwrap();
    assert!(e.unwrap_err().to_string().contains("ended at the desktop"));
    let c = r.client();
    flowing(&c, 5).await;
    c.quit().await.unwrap();
    sleep(MS * 300).await;
    assert!(h.peer().is_none() && h.waiting_for().is_none(), "leaving on purpose keeps nothing open");
}

#[tokio::test(flavor = "multi_thread")]
async fn clipboard_only_flows_while_enabled() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 5).await;
    let host = r.platform.clip.clone();
    *host.shared.lock() = Some("secret".into());
    *c.clip.shared.lock() = Some("private".into());
    sleep(S * 2).await;
    assert!(host.received.lock().is_empty() && c.clip.received.lock().is_empty());
    let _ = c.cmd.send(Command::ToggleClipboard);
    sleep(MS * 500).await;
    *host.shared.lock() = Some("from host".into());
    *c.clip.shared.lock() = Some("from laptop".into());
    wait("both ways", S * 3, || !host.received.lock().is_empty() && !c.clip.received.lock().is_empty()).await.unwrap();
    assert_eq!(*host.received.lock(), ["from laptop"]);
    assert_eq!(*c.clip.received.lock(), ["from host"]);
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_host_is_found_again() {
    let mut r = rig().await;
    let c = r.client();
    flowing(&c, 5).await;
    r.restart_host().await.unwrap();
    wait("reconnect", S * 8, || c.sample().disconnects == 1 && c.sample().state == "connected").await.unwrap();
    flowing(&c, 10).await;
    assert_eq!(c.sample().resumed, 0);
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_laptop_is_told_the_host_is_busy() {
    let r = rig().await;
    let other = Identity::generate("other").unwrap();
    TrustStore::new(&r.cfg.dir).add(other.fingerprint(), "other").unwrap();
    let a = r.client();
    flowing(&a, 5).await;
    let b = r.client_as(other, r.host_fp);
    wait("busy", S * 3, || b.sample().last_disconnect.contains("busy")).await.unwrap();
    flowing(&a, 5).await;
    assert_eq!(a.sample().disconnects, 0);
    a.quit().await.unwrap();
    flowing(&b, 5).await;
    b.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn key_and_token_rotation_is_invisible() {
    let r = Rig::new(small(), |c| c.rotate_every = S).await.unwrap();
    let c = r.client();
    flowing(&c, 5).await;
    wait("rotations", S * 8, || r.host.as_ref().unwrap().events().count("security") >= 3).await.unwrap();
    assert_eq!(c.sample().disconnects, 0);
    r.proxy.set(Impairment { down: true, ..Default::default() });
    sleep(S * 2).await;
    r.proxy.set(Impairment::default());
    flowing(&c, 5).await;
    sleep(MS * 500).await;
    assert_eq!(c.sample().resumed, 1);
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_narrow_link_stays_smooth_and_current() {
    let r = Rig::new(TestPlatform::new(1280, 720), |_| {}).await.unwrap();
    let c = r.client();
    flowing(&c, 20).await;
    r.proxy.set(Impairment { kbps: 2_500, queue_ms: 500, delay_ms: 2.0, ..Default::default() });
    // How quality gives way is the controller's business (its own tests cover
    // that). What counts: the stream fits, stays smooth and stays current.
    sleep(S * 12).await;
    let (from, start, mut worst) = (c.stamps().0, Instant::now(), 0f32);
    while start.elapsed() < S * 5 {
        sleep(MS * 50).await;
        worst = worst.max(c.sample().latency_ms);
    }
    let fps = (c.stamps().0 - from) as f64 / start.elapsed().as_secs_f64();
    let x = c.sample();
    println!("worst delay {worst} ms, {} at {fps:.1} fps, {:.2} Mbps", x.tier_name, x.recv_mbps);
    assert!(worst < 400.0, "{worst}");
    assert!(fps > 10.0, "{fps}");
    assert!(x.recv_mbps < 2.6, "{}", x.recv_mbps);
    assert_eq!((x.disconnects, c.stamps().1), (0, 0));
    c.quit().await.unwrap();
}

/// Asking for keyframes too eagerly once froze the picture for five seconds at
/// a time: each large keyframe delayed the next.
#[tokio::test(flavor = "multi_thread")]
async fn a_collapsing_link_does_not_freeze_the_picture() {
    let r = Rig::new(TestPlatform::new(1280, 720), |_| {}).await.unwrap();
    let c = r.client();
    flowing(&c, 60).await;
    r.proxy.set(Impairment { loss: 8.0, delay_ms: 8.0, jitter_ms: 25.0, kbps: 6_000, ..Default::default() });
    let (mut seen, mut since, mut worst) = (c.stamps().0, Instant::now(), Duration::ZERO);
    let end = Instant::now() + S * 15;
    while Instant::now() < end {
        sleep(MS * 10).await;
        if c.stamps().0 != seen {
            (seen, since) = (c.stamps().0, Instant::now());
        }
        worst = worst.max(since.elapsed());
    }
    println!("longest freeze {worst:?}");
    assert!(worst < MS * 2500, "{worst:?}");
    assert_eq!(c.stamps().1, 0);
    c.quit().await.unwrap();
}

/// The host pauses when confirmations stop. Losing them must only ever cost a
/// moment, however unlucky the pattern.
#[tokio::test(flavor = "multi_thread")]
async fn lost_confirmations_never_stop_the_picture() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 5).await;
    let mut worst = Duration::ZERO;
    for _ in 0..60 {
        r.proxy.set(Impairment { down: true, ..Default::default() });
        sleep(MS * 25).await;
        r.proxy.set(Impairment::default());
        worst = worst.max(flowing(&c, 2).await);
    }
    println!("worst pause after a 25 ms gap: {worst:?}");
    assert!(worst < S, "{worst:?}");
    assert_eq!(c.sample().disconnects, 0);
    c.quit().await.unwrap();
}

/// Runs in its own process, so other tests cannot disturb the counts.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn reconnects_leave_nothing_behind() {
    use homewire_netlab::soak::count;
    if std::env::var_os("HOMEWIRE_LEAK_CHILD").is_none() {
        let st = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "reconnects_leave_nothing_behind", "--nocapture"])
            .env("HOMEWIRE_LEAK_CHILD", "1")
            .status()
            .unwrap();
        assert!(st.success());
        return;
    }
    let r = Arc::new(rig().await);
    // The proxy keeps a socket per client address for a minute, as a router
    // would, and would hide a real leak.
    let c = r.direct_client();
    flowing(&c, 10).await;
    let _ = c.cmd.send(Command::Reconnect);
    sleep(S).await;
    flowing(&c, 5).await;
    sleep(S * 2).await;
    let before = (count("/proc/self/fd"), count("/proc/self/task"));
    for _ in 0..40 {
        let _ = c.cmd.send(Command::Reconnect);
        sleep(MS * 60).await;
        flowing(&c, 2).await;
    }
    sleep(S * 4).await;
    let after = (count("/proc/self/fd"), count("/proc/self/task"));
    println!("files and threads: {before:?} -> {after:?}");
    // tokio's blocking pool may keep a few idle threads.
    assert!(after.0 <= before.0 + 1, "{before:?} {after:?}");
    assert!(after.1 <= before.1 + 3, "{before:?} {after:?}");
    assert_eq!(c.sample().disconnects, 41);
    assert_eq!(c.sample().resumed, 41);
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_reaches_the_desktop_while_the_laptop_has_control() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 5).await;
    let seen = r.platform.injected.clone();
    c.s.input.key(A, true);
    wait("press", S * 2, || seen.0.lock().contains(&Injected::Key(A, true))).await.unwrap();
    c.s.input.set_paused(true);
    wait("release", S * 2, || seen.0.lock().contains(&Injected::Key(A, false))).await.unwrap();
    seen.take();
    for i in 0..20 {
        c.s.input.key(A, i % 2 == 0);
        c.s.input.move_rel(5, 5);
        c.s.input.button(Button::Left, i % 2 == 0);
        sleep(MS * 10).await;
    }
    sleep(MS * 500).await;
    assert_eq!(seen.0.lock().as_slice(), &[], "input leaked to the desktop");
    flowing(&c, 5).await;
    c.s.input.set_paused(false);
    c.s.input.key(A, true);
    c.s.input.key(A, false);
    wait("keys again", S * 2, || seen.0.lock().as_slice() == [Injected::Key(A, true), Injected::Key(A, false)]).await.unwrap();
    c.quit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_laptop_learns_why_clicks_do_nothing() {
    let r = rig().await;
    let c = r.client();
    flowing(&c, 5).await;
    assert_eq!(*c.s.blocked.lock(), None);
    *r.platform.blocked.lock() = Some("Taskmgr.exe".into());
    wait("the reason", S * 2, || c.s.blocked.lock().as_deref() == Some("Taskmgr.exe")).await.unwrap();
    *r.platform.blocked.lock() = None;
    wait("the all-clear", S * 2, || c.s.blocked.lock().is_none()).await.unwrap();
    c.quit().await.unwrap();
}
