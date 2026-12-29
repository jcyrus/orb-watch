//! Tiered automatic idle manager, SSH session guard, and opt-in Linux suspend-to-RAM (`mem`).

use std::fs;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleTier {
    /// Screen on (or docked) with radios awake.
    Active,
    /// Tier 1: panel/CPU/ABOX idle, radios still warm during grace period.
    ScreenOff,
    /// Tier 1 (AOD): panel in DOZE_SUSPEND, radios still warm during grace period.
    Aod,
    /// Tier 2: Wi-Fi & BLE runtime-suspended (Lazy Wake active).
    DeepIdle,
    /// Tier 2 (AOD): panel in DOZE_SUSPEND, Wi-Fi & BLE runtime-suspended.
    AodDeepIdle,
    /// Screen ON showing Clock only while radios remain asleep.
    ClockPeek,
    /// Tier 3: kernel suspend-to-RAM (opt-in).
    MemSuspend,
}

impl IdleTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::ScreenOff => "Screen off",
            Self::Aod => "AOD",
            Self::DeepIdle => "Radios asleep",
            Self::AodDeepIdle => "AOD · Radios off",
            Self::ClockPeek => "Clock peek",
            Self::MemSuspend => "RAM sleep",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct IdleInputs {
    pub now: Instant,
    pub docked: bool,
    pub screen_active: bool,
    pub aod_active: bool,
    pub secs_until_next_minute: u64,
    pub turn_busy: bool,
    pub ssh_active: bool,
    pub update_mode: bool,
    pub menu_connecting: bool,
    pub nfc_active: bool,
    pub level_active: bool,
    pub auto_idle_enabled: bool,
    pub suspend_ram_enabled: bool,
    pub radio_sleep_secs: u64,
    pub suspend_secs: u64,
    pub next_timer_in: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleAction {
    None,
    EnterDeepIdle,
    WakeRadios,
    EnterMemSuspend { wake_after_secs: u64 },
}

const DEFAULT_WAKEALARM_SECS: u64 = 1800; // 30-min battery safety check
const RADIO_WAKE_WINDOW: Duration = Duration::from_secs(12);
const MIN_RADIO_SLEEP_SECS: u64 = 15;
const MIN_SUSPEND_SECS: u64 = 30;
const MIN_TIMER_HEADROOM: Duration = Duration::from_secs(15);
const AOD_MEM_REARM_DELAY: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub struct IdlePolicy {
    tier: IdleTier,
    screen_off_since: Option<Instant>,
    deep_idle_since: Option<Instant>,
    aod_mem_rearm_at: Option<Instant>,
    radios_asleep: bool,
    radios_waking_until: Option<Instant>,
    suspend_count: u32,
    total_suspend_secs: u64,
    last_mem_resume: Option<Instant>,
}

impl Default for IdlePolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl IdlePolicy {
    pub fn new() -> Self {
        Self {
            tier: IdleTier::Active,
            screen_off_since: None,
            deep_idle_since: None,
            aod_mem_rearm_at: None,
            radios_asleep: false,
            radios_waking_until: None,
            suspend_count: 0,
            total_suspend_secs: 0,
            last_mem_resume: None,
        }
    }

    pub fn tier(&self) -> IdleTier {
        self.tier
    }

    pub fn radios_asleep(&self) -> bool {
        self.radios_asleep
    }

    pub fn is_radios_waking(&self, now: Instant) -> bool {
        self.radios_waking_until.is_some_and(|until| now < until)
    }

    pub fn suspend_count(&self) -> u32 {
        self.suspend_count
    }

    #[allow(dead_code)]
    pub fn total_suspend_secs(&self) -> u64 {
        self.total_suspend_secs
    }

    #[allow(dead_code)]
    pub fn last_mem_resume(&self) -> Option<Instant> {
        self.last_mem_resume
    }

    pub fn poll_interval(&self, now: Instant) -> Duration {
        if self.is_radios_waking(now) {
            return Duration::from_secs(1);
        }
        match self.tier {
            IdleTier::Active | IdleTier::ClockPeek => Duration::from_secs(2),
            IdleTier::ScreenOff | IdleTier::Aod => Duration::from_secs(15),
            IdleTier::DeepIdle | IdleTier::AodDeepIdle | IdleTier::MemSuspend => {
                Duration::from_secs(60)
            }
        }
    }

    /// Returns the exact instant when the next idle tier transition becomes eligible.
    pub fn next_transition_deadline(
        &self,
        auto_idle_enabled: bool,
        suspend_ram_enabled: bool,
        radio_sleep_secs: u64,
        suspend_secs: u64,
    ) -> Option<Instant> {
        if !auto_idle_enabled {
            return None;
        }
        if self.radios_asleep {
            if suspend_ram_enabled
                && matches!(self.tier, IdleTier::DeepIdle | IdleTier::AodDeepIdle)
            {
                if self.tier == IdleTier::AodDeepIdle {
                    if let Some(rearm) = self.aod_mem_rearm_at {
                        return Some(rearm);
                    }
                }
                self.deep_idle_since
                    .map(|t| t + Duration::from_secs(suspend_secs.max(MIN_SUSPEND_SECS)))
            } else {
                None
            }
        } else if matches!(self.tier, IdleTier::ScreenOff | IdleTier::Aod) {
            self.screen_off_since
                .map(|t| t + Duration::from_secs(radio_sleep_secs.max(MIN_RADIO_SLEEP_SECS)))
        } else {
            None
        }
    }

    /// Mark a clock-only screen wake so radios remain asleep during quick time checks.
    pub fn on_clock_peek(&mut self) {
        if self.radios_asleep {
            self.tier = IdleTier::ClockPeek;
            self.screen_off_since = None;
            self.aod_mem_rearm_at = None;
        }
    }

    /// Transition out of radio sleep when the user docks, opens a networked screen, or presses PTT.
    /// Returns `true` if radios were asleep and the caller should resume Wi-Fi/BLE asynchronously.
    pub fn request_radios_wake(&mut self, now: Instant) -> bool {
        self.screen_off_since = None;
        self.deep_idle_since = None;
        self.aod_mem_rearm_at = None;
        self.tier = IdleTier::Active;
        if self.radios_asleep {
            self.radios_asleep = false;
            self.radios_waking_until = Some(now + RADIO_WAKE_WINDOW);
            true
        } else {
            false
        }
    }

    pub fn note_mem_resume(&mut self, now: Instant, slept: Duration, aod_tick_resume: bool) {
        self.suspend_count = self.suspend_count.saturating_add(1);
        self.total_suspend_secs = self.total_suspend_secs.saturating_add(slept.as_secs());
        self.last_mem_resume = Some(now);
        if aod_tick_resume {
            self.tier = IdleTier::AodDeepIdle;
            self.aod_mem_rearm_at = Some(now + AOD_MEM_REARM_DELAY);
        } else {
            self.tier = IdleTier::DeepIdle;
            self.deep_idle_since = Some(now);
            self.aod_mem_rearm_at = None;
        }
    }

    pub fn evaluate(&mut self, inp: IdleInputs) -> IdleAction {
        if self
            .radios_waking_until
            .is_some_and(|until| inp.now >= until)
        {
            self.radios_waking_until = None;
        }

        if inp.docked {
            if self.request_radios_wake(inp.now) {
                return IdleAction::WakeRadios;
            }
            return IdleAction::None;
        }

        if inp.screen_active {
            self.screen_off_since = None;
            self.aod_mem_rearm_at = None;
            self.tier = if self.radios_asleep {
                IdleTier::ClockPeek
            } else {
                IdleTier::Active
            };
            return IdleAction::None;
        }

        // Off-charger with screen powered down or in hardware AOD
        let off_since = *self.screen_off_since.get_or_insert(inp.now);
        let inhibited = inp.turn_busy
            || inp.ssh_active
            || inp.update_mode
            || inp.menu_connecting
            || inp.nfc_active
            || inp.level_active;

        if self.radios_asleep {
            self.tier = if inp.aod_active {
                IdleTier::AodDeepIdle
            } else {
                IdleTier::DeepIdle
            };
            let deep_since = *self.deep_idle_since.get_or_insert(inp.now);
            if !inp.auto_idle_enabled || inp.update_mode {
                self.request_radios_wake(inp.now);
                return IdleAction::WakeRadios;
            }
            let timer_ok = inp
                .next_timer_in
                .is_none_or(|d| d >= MIN_TIMER_HEADROOM);
            let aod_minute_ok =
                !inp.aod_active || inp.secs_until_next_minute >= MIN_TIMER_HEADROOM.as_secs();
            let wait_elapsed = if inp.aod_active && self.aod_mem_rearm_at.is_some() {
                self.aod_mem_rearm_at.is_some_and(|t| inp.now >= t)
            } else {
                inp.now.duration_since(deep_since)
                    >= Duration::from_secs(inp.suspend_secs.max(MIN_SUSPEND_SECS))
            };
            if inp.suspend_ram_enabled && !inhibited && timer_ok && aod_minute_ok && wait_elapsed {
                let timer_wake = inp
                    .next_timer_in
                    .map(|d| d.as_secs().saturating_sub(2).max(5))
                    .unwrap_or(DEFAULT_WAKEALARM_SECS);
                let wake_after_secs = if inp.aod_active {
                    let aod_wake = inp.secs_until_next_minute.saturating_sub(1).max(5);
                    timer_wake.min(aod_wake).min(DEFAULT_WAKEALARM_SECS)
                } else {
                    timer_wake.min(DEFAULT_WAKEALARM_SECS)
                };
                self.aod_mem_rearm_at = None;
                self.tier = IdleTier::MemSuspend;
                return IdleAction::EnterMemSuspend { wake_after_secs };
            }
            return IdleAction::None;
        }

        self.tier = if inp.aod_active {
            IdleTier::Aod
        } else {
            IdleTier::ScreenOff
        };
        if inp.auto_idle_enabled
            && !inhibited
            && inp.now.duration_since(off_since)
                >= Duration::from_secs(inp.radio_sleep_secs.max(MIN_RADIO_SLEEP_SECS))
        {
            self.radios_asleep = true;
            self.tier = if inp.aod_active {
                IdleTier::AodDeepIdle
            } else {
                IdleTier::DeepIdle
            };
            self.deep_idle_since = Some(inp.now);
            return IdleAction::EnterDeepIdle;
        }
        IdleAction::None
    }
}

/// Returns true if `contents` (from `/proc/net/tcp` or `/proc/net/tcp6`) has any
/// `ESTABLISHED` (`01`) socket bound to local `port`.
pub fn parse_proc_net_tcp_has_established_port(contents: &str, port: u16) -> bool {
    let suffix = format!(":{port:04X}");
    for line in contents.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let _sl = cols.next();
        let Some(local_addr) = cols.next() else {
            continue;
        };
        let _rem_addr = cols.next();
        let Some(state) = cols.next() else {
            continue;
        };
        if state == "01" && local_addr.to_ascii_uppercase().ends_with(&suffix) {
            return true;
        }
    }
    false
}

/// Returns true when an SSH client is actively connected on port 22.
pub fn has_active_ssh_session() -> bool {
    ["/proc/net/tcp", "/proc/net/tcp6"].iter().any(|path| {
        fs::read_to_string(path)
            .map(|raw| parse_proc_net_tcp_has_established_port(&raw, 22))
            .unwrap_or(false)
    })
}

/// Runtime-suspend Wi-Fi & BLE and guarantee GPS/NFC stand down (never alters user prefs).
pub fn suspend_radios_for_idle() {
    crate::wifi::suspend_runtime();
    crate::hw::switches::suspend_ble_runtime();
    crate::hw::switches::force_gps_standby();
    crate::hw::nfc::force_nfc_power_off();
}

/// Resume Wi-Fi & BLE according to persisted user preferences.
pub fn resume_radios_from_idle() {
    crate::wifi::resume_runtime();
    crate::hw::switches::resume_ble_runtime();
}

/// Enter Linux suspend-to-RAM (`mem`), arming the RTC wakealarm and guaranteeing wakelock restore.
#[cfg(target_os = "linux")]
pub fn enter_mem_suspend(
    wake_after_secs: u64,
    full_pd_off: bool,
    aod_active: bool,
) -> anyhow::Result<Duration> {
    use crate::hw::switches;
    use std::time::{SystemTime, UNIX_EPOCH};

    // Never power off pd-dispaud while the AMOLED panel is self-refreshing in DOZE_SUSPEND.
    let effective_full_pd_off = full_pd_off && !aod_active;

    const WAKE_LOCK: &str = "/sys/power/wake_lock";
    const WAKE_UNLOCK: &str = "/sys/power/wake_unlock";
    const PM_STATE: &str = "/sys/power/state";
    const RTC_WAKEALARM: &str = "/sys/class/rtc/rtc0/wakealarm";
    const SLEEP_PD_OFF: &str = "/sys/module/exynos_pd/parameters/r800_sleep_pd_off";
    const DISPAUD_SLEEP_OFF: &str = "/sys/module/exynos_pd/parameters/r800_dispaud_sleep_off";

    struct WakeLockGuard {
        full_pd_off: bool,
    }
    impl Drop for WakeLockGuard {
        fn drop(&mut self) {
            let _ = fs::write(WAKE_LOCK, b"orb-watch\n");
            let _ = fs::write(RTC_WAKEALARM, b"0\n");
            if !self.full_pd_off && switches::deep_idle_enabled() {
                switches::apply_deep_idle(true);
            }
        }
    }

    // 1. Arm RTC wakealarm for timers / minute ticks / periodic battery checks
    let _ = fs::write(RTC_WAKEALARM, b"0\n");
    if wake_after_secs > 0 {
        if let Ok(now_epoch) = SystemTime::now().duration_since(UNIX_EPOCH) {
            let target = now_epoch.as_secs().saturating_add(wake_after_secs);
            let _ = fs::write(RTC_WAKEALARM, format!("{target}\n"));
        }
    }

    // 2. Configure SM-R800 sleep domain policy
    if effective_full_pd_off {
        let _ = fs::write(SLEEP_PD_OFF, b"3\n");
        let _ = fs::write(DISPAUD_SLEEP_OFF, b"Y\n");
        if switches::read_uptime_secs().unwrap_or(0.0) >= 25.0 {
            switches::apply_abox_rtpm(true);
        }
    } else {
        // Safe Light Suspend: keep ABOX MIF-hold so firmware uses reliable "MIF blocked" sleep
        let _ = fs::write(SLEEP_PD_OFF, b"0\n");
        let _ = fs::write(DISPAUD_SLEEP_OFF, b"N\n");
        switches::apply_abox_rtpm(false);
    }

    // 3. Drop wakelock with guaranteed RAII re-acquisition
    let _guard = WakeLockGuard {
        full_pd_off: effective_full_pd_off,
    };
    let _ = fs::write(WAKE_UNLOCK, b"orb-watch\n");

    let started = Instant::now();
    fs::write(PM_STATE, b"mem\n")?;
    Ok(started.elapsed())
}

#[cfg(not(target_os = "linux"))]
pub fn enter_mem_suspend(
    _wake_after_secs: u64,
    _full_pd_off: bool,
    _aod_active: bool,
) -> anyhow::Result<Duration> {
    Ok(Duration::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(now: Instant) -> IdleInputs {
        IdleInputs {
            now,
            docked: false,
            screen_active: false,
            aod_active: false,
            secs_until_next_minute: 60,
            turn_busy: false,
            ssh_active: false,
            update_mode: false,
            menu_connecting: false,
            nfc_active: false,
            level_active: false,
            auto_idle_enabled: true,
            suspend_ram_enabled: false,
            radio_sleep_secs: 90,
            suspend_secs: 180,
            next_timer_in: None,
        }
    }

    #[test]
    fn clock_peek_never_wakes_asleep_radios() {
        let t0 = Instant::now();
        let mut p = IdlePolicy::new();

        // Screen off -> ScreenOff -> DeepIdle at 90s
        assert_eq!(p.evaluate(inputs(t0)), IdleAction::None);
        assert_eq!(p.tier(), IdleTier::ScreenOff);
        assert_eq!(p.poll_interval(t0), Duration::from_secs(15));

        assert_eq!(
            p.evaluate(inputs(t0 + Duration::from_secs(89))),
            IdleAction::None
        );
        assert_eq!(
            p.evaluate(inputs(t0 + Duration::from_secs(90))),
            IdleAction::EnterDeepIdle
        );
        assert_eq!(p.tier(), IdleTier::DeepIdle);
        assert!(p.radios_asleep());
        assert_eq!(p.poll_interval(t0 + Duration::from_secs(90)), Duration::from_secs(60));

        // User wakes screen just to check time -> ClockPeek, radios remain asleep
        p.on_clock_peek();
        assert_eq!(p.tier(), IdleTier::ClockPeek);
        let mut peek = inputs(t0 + Duration::from_secs(95));
        peek.screen_active = true;
        assert_eq!(p.evaluate(peek), IdleAction::None);
        assert_eq!(p.tier(), IdleTier::ClockPeek);
        assert!(p.radios_asleep());

        // Screen sleeps again -> returns straight to DeepIdle without re-triggering EnterDeepIdle
        assert_eq!(
            p.evaluate(inputs(t0 + Duration::from_secs(105))),
            IdleAction::None
        );
        assert_eq!(p.tier(), IdleTier::DeepIdle);
        assert!(p.radios_asleep());
    }

    #[test]
    fn dock_and_explicit_wake_resume_radios() {
        let t0 = Instant::now();
        let mut p = IdlePolicy::new();
        p.evaluate(inputs(t0));
        assert_eq!(
            p.evaluate(inputs(t0 + Duration::from_secs(90))),
            IdleAction::EnterDeepIdle
        );

        let mut docked = inputs(t0 + Duration::from_secs(100));
        docked.docked = true;
        assert_eq!(p.evaluate(docked), IdleAction::WakeRadios);
        assert_eq!(p.tier(), IdleTier::Active);
        assert!(!p.radios_asleep());
        assert!(p.is_radios_waking(t0 + Duration::from_secs(105)));
        assert_eq!(
            p.poll_interval(t0 + Duration::from_secs(105)),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn inhibits_idle_when_ssh_busy_nfc_level_or_connecting() {
        let t0 = Instant::now();
        for kind in 0..5 {
            let mut p = IdlePolicy::new();
            let mut i0 = inputs(t0);
            let mut i1 = inputs(t0 + Duration::from_secs(120));
            match kind {
                0 => {
                    i0.ssh_active = true;
                    i1.ssh_active = true;
                }
                1 => {
                    i0.turn_busy = true;
                    i1.turn_busy = true;
                }
                2 => {
                    i0.menu_connecting = true;
                    i1.menu_connecting = true;
                }
                3 => {
                    i0.nfc_active = true;
                    i1.nfc_active = true;
                }
                _ => {
                    i0.level_active = true;
                    i1.level_active = true;
                }
            }
            assert_eq!(p.evaluate(i0), IdleAction::None);
            assert_eq!(p.evaluate(i1), IdleAction::None);
            assert!(!p.radios_asleep());
        }
    }

    #[test]
    fn mem_suspend_respects_timers_and_resume_resets_timer() {
        let t0 = Instant::now();
        let mut p = IdlePolicy::new();
        let mut base = inputs(t0);
        base.suspend_ram_enabled = true;

        p.evaluate(base);
        let mut t1 = base;
        t1.now = t0 + Duration::from_secs(90);
        assert_eq!(p.evaluate(t1), IdleAction::EnterDeepIdle);

        // Imminent timer (<15s) inhibits suspend
        let mut soon = t1;
        soon.now = t0 + Duration::from_secs(300);
        soon.next_timer_in = Some(Duration::from_secs(10));
        assert_eq!(p.evaluate(soon), IdleAction::None);

        // Farther timer triggers suspend with wakealarm 2s early
        let mut later = soon;
        later.next_timer_in = Some(Duration::from_secs(120));
        assert_eq!(
            p.evaluate(later),
            IdleAction::EnterMemSuspend {
                wake_after_secs: 118
            }
        );
        assert_eq!(p.tier(), IdleTier::MemSuspend);

        // Resume resets deep_idle_since so we don't suspend again immediately
        let wake_t = t0 + Duration::from_secs(418);
        p.note_mem_resume(wake_t, Duration::from_secs(118), false);
        assert_eq!(p.suspend_count(), 1);
        assert_eq!(p.total_suspend_secs(), 118);
        assert_eq!(p.tier(), IdleTier::DeepIdle);

        let mut after_wake = base;
        after_wake.now = wake_t + Duration::from_secs(10);
        assert_eq!(p.evaluate(after_wake), IdleAction::None);

        after_wake.now = wake_t + Duration::from_secs(180);
        assert_eq!(
            p.evaluate(after_wake),
            IdleAction::EnterMemSuspend {
                wake_after_secs: 1800
            }
        );
    }

    #[test]
    fn disabling_auto_idle_wakes_sleeping_radios() {
        let t0 = Instant::now();
        let mut p = IdlePolicy::new();
        p.evaluate(inputs(t0));
        assert_eq!(
            p.evaluate(inputs(t0 + Duration::from_secs(90))),
            IdleAction::EnterDeepIdle
        );

        let mut off = inputs(t0 + Duration::from_secs(100));
        off.auto_idle_enabled = false;
        assert_eq!(p.evaluate(off), IdleAction::WakeRadios);
        assert!(!p.radios_asleep());
    }

    #[test]
    fn update_mode_inhibits_deep_idle_and_mem_suspend_and_wakes_asleep_radios() {
        let t0 = Instant::now();
        let mut p = IdlePolicy::new();
        let mut um = inputs(t0);
        um.update_mode = true;
        um.suspend_ram_enabled = true;
        assert_eq!(p.evaluate(um), IdleAction::None);
        assert_eq!(p.tier(), IdleTier::ScreenOff);

        um.now = t0 + Duration::from_secs(600);
        assert_eq!(p.evaluate(um), IdleAction::None);
        assert!(!p.radios_asleep());
        assert_eq!(p.tier(), IdleTier::ScreenOff);

        // Entering Update Mode while radios are already asleep wakes them immediately
        let mut p2 = IdlePolicy::new();
        p2.evaluate(inputs(t0));
        assert_eq!(
            p2.evaluate(inputs(t0 + Duration::from_secs(90))),
            IdleAction::EnterDeepIdle
        );
        let mut wake = inputs(t0 + Duration::from_secs(100));
        wake.update_mode = true;
        assert_eq!(p2.evaluate(wake), IdleAction::WakeRadios);
        assert!(!p2.radios_asleep());
        assert_eq!(p2.tier(), IdleTier::Active);
    }

    #[test]
    fn parses_proc_net_tcp_for_established_ssh() {
        let listen_only = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12345 1 00000000 100 0 0 10 0
   1: C301A8C0:9ABC 01010101:01BB 01 00000000:00000000 00:00000000 00000000     0        0 23456 1 00000000 20 4 30 10 -1
";
        assert!(!parse_proc_net_tcp_has_established_port(listen_only, 22));
        assert!(parse_proc_net_tcp_has_established_port(listen_only, 0x9ABC));

        let with_ssh = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12345 1 00000000 100 0 0 10 0
   1: C301A8C0:0016 0A01A8C0:D123 01 00000000:00000000 00:00000000 00000000     0        0 34567 1 00000000 20 4 30 10 -1
";
        assert!(parse_proc_net_tcp_has_established_port(with_ssh, 22));
    }

    #[test]
    fn aod_enters_deep_idle_and_preserves_clock_peek() {
        let t0 = Instant::now();
        let mut p = IdlePolicy::new();
        let mut aod = inputs(t0);
        aod.aod_active = true;

        assert_eq!(p.evaluate(aod), IdleAction::None);
        assert_eq!(p.tier(), IdleTier::Aod);
        assert_eq!(p.poll_interval(t0), Duration::from_secs(15));

        aod.now = t0 + Duration::from_secs(90);
        assert_eq!(p.evaluate(aod), IdleAction::EnterDeepIdle);
        assert_eq!(p.tier(), IdleTier::AodDeepIdle);
        assert!(p.radios_asleep());
        assert_eq!(p.poll_interval(aod.now), Duration::from_secs(60));

        // Waking from AOD to check full clock keeps radios asleep
        p.on_clock_peek();
        let mut peek = inputs(t0 + Duration::from_secs(95));
        peek.screen_active = true;
        assert_eq!(p.evaluate(peek), IdleAction::None);
        assert_eq!(p.tier(), IdleTier::ClockPeek);
        assert!(p.radios_asleep());

        // Returning to AOD goes straight back to AodDeepIdle
        aod.now = t0 + Duration::from_secs(105);
        assert_eq!(p.evaluate(aod), IdleAction::None);
        assert_eq!(p.tier(), IdleTier::AodDeepIdle);
        assert!(p.radios_asleep());
    }

    #[test]
    fn aod_mem_suspend_aligns_to_next_minute_and_rearms_quickly() {
        let t0 = Instant::now();
        let mut p = IdlePolicy::new();
        let mut aod = inputs(t0);
        aod.aod_active = true;
        aod.suspend_ram_enabled = true;
        aod.secs_until_next_minute = 45;

        assert_eq!(p.evaluate(aod), IdleAction::None);
        aod.now = t0 + Duration::from_secs(90);
        assert_eq!(p.evaluate(aod), IdleAction::EnterDeepIdle);

        // After suspend_secs (180s), align wakealarm to secs_until_next_minute - 1
        aod.now = t0 + Duration::from_secs(270);
        assert_eq!(
            p.evaluate(aod),
            IdleAction::EnterMemSuspend {
                wake_after_secs: 44
            }
        );

        // RTC resume in AOD mode re-arms fast (2s) instead of waiting another 180s
        let wake_t = t0 + Duration::from_secs(314);
        p.note_mem_resume(wake_t, Duration::from_secs(44), true);
        assert_eq!(p.tier(), IdleTier::AodDeepIdle);

        let mut after_1s = aod;
        after_1s.now = wake_t + Duration::from_secs(1);
        after_1s.secs_until_next_minute = 59;
        assert_eq!(p.evaluate(after_1s), IdleAction::None);

        let mut after_2s = aod;
        after_2s.now = wake_t + Duration::from_secs(2);
        after_2s.secs_until_next_minute = 58;
        assert_eq!(
            p.evaluate(after_2s),
            IdleAction::EnterMemSuspend {
                wake_after_secs: 57
            }
        );
    }

    #[test]
    fn aod_mem_suspend_defers_when_minute_tick_imminent() {
        let t0 = Instant::now();
        let mut p = IdlePolicy::new();
        let mut aod = inputs(t0);
        aod.aod_active = true;
        aod.suspend_ram_enabled = true;

        p.evaluate(aod);
        aod.now = t0 + Duration::from_secs(90);
        assert_eq!(p.evaluate(aod), IdleAction::EnterDeepIdle);

        aod.now = t0 + Duration::from_secs(270);
        aod.secs_until_next_minute = 10; // < 15s headroom
        assert_eq!(p.evaluate(aod), IdleAction::None);
        assert_eq!(p.tier(), IdleTier::AodDeepIdle);

        aod.secs_until_next_minute = 58;
        assert_eq!(
            p.evaluate(aod),
            IdleAction::EnterMemSuspend {
                wake_after_secs: 57
            }
        );
    }
}
