//! App Drawer registry and navigation state for orb-watch.

use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppId {
    Translate,
    Assistant,
    Timer,
    Level,
    KeyCard,
    Settings,
}

pub const ALL: [AppId; 6] = [
    AppId::Translate,
    AppId::Assistant,
    AppId::Timer,
    AppId::Level,
    AppId::KeyCard,
    AppId::Settings,
];

impl AppId {
    pub fn title(self) -> &'static str {
        match self {
            Self::Translate => "Translate",
            Self::Assistant => "Assistant",
            Self::Timer => "Timer",
            Self::Level => "Level",
            Self::KeyCard => "NFC Card",
            Self::Settings => "Settings",
        }
    }

    pub fn accent_rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Translate => (88, 224, 198),
            Self::Assistant => (96, 188, 255),
            Self::Timer => (246, 193, 111),
            Self::Level => (146, 220, 197),
            Self::KeyCard => (104, 232, 166),
            Self::Settings => (196, 206, 210),
        }
    }

    pub fn subtitle(self, pair_badge: &str, timer: Option<Instant>) -> String {
        match self {
            Self::Translate => pair_badge.to_string(),
            Self::Assistant => "Voice AI".to_string(),
            Self::Timer => match timer {
                Some(dl) => {
                    let mins = dl.saturating_duration_since(Instant::now()).as_secs().div_ceil(60);
                    format!("{mins} min left")
                }
                None => "Countdown".to_string(),
            },
            Self::Level => "Bubble level".to_string(),
            Self::KeyCard => "Tap to share".to_string(),
            Self::Settings => "Power & switches".to_string(),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct DrawerState {
    pub selected: usize,
}

impl DrawerState {
    pub fn turn(&mut self, delta: i32) {
        let step = delta.signum();
        self.selected =
            (self.selected as i32 + step).rem_euclid(ALL.len() as i32) as usize;
    }

    pub fn current(&self) -> AppId {
        ALL[self.selected.min(ALL.len() - 1)]
    }

    pub fn select(&mut self, idx: usize) {
        if idx < ALL.len() {
            self.selected = idx;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawer_wraps_around_all_apps() {
        let mut d = DrawerState::default();
        assert_eq!(d.current(), AppId::Translate);
        d.turn(-1);
        assert_eq!(d.current(), AppId::Settings);
        d.turn(1);
        assert_eq!(d.current(), AppId::Translate);
    }
}
