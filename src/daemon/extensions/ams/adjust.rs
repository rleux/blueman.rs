use super::*;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) enum Adjustment {
    Repeat(u8),
    Shuffle(bool),
    Volume(f64),
}

pub(super) fn mode(media: &Media, key: (u8, u8)) -> Option<u8> {
    media
        .metadata
        .borrow()
        .get(&key)?
        .parse()
        .ok()
        .filter(|v| *v <= 2)
}

impl Adjustment {
    pub fn parse(name: &str, value: &glib::Variant) -> Option<Self> {
        match name {
            "LoopStatus" => Some(Self::Repeat(match value.get::<String>()?.as_str() {
                "None" => 0,
                "Track" => 1,
                "Playlist" => 2,
                _ => return None,
            })),
            "Shuffle" => Some(Self::Shuffle(value.get()?)),
            "Volume" => value
                .get::<f64>()
                .filter(|v| v.is_finite())
                .map(|v| Self::Volume(v.clamp(0.0, 1.0))),
            _ => None,
        }
    }

    fn key(self) -> (u8, u8) {
        match self {
            Self::Repeat(_) => (1, 3),
            Self::Shuffle(_) => (1, 2),
            Self::Volume(_) => (0, 2),
        }
    }

    fn value(self, media: &Media) -> Option<f64> {
        match self {
            Self::Volume(_) => media
                .metadata
                .borrow()
                .get(&self.key())?
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v)),
            _ => mode(media, self.key()).map(f64::from),
        }
    }

    fn command(self, value: f64) -> Option<u8> {
        match self {
            Self::Repeat(target) => (value != f64::from(target)).then_some(7),
            Self::Shuffle(target) => ((value != 0.0) != target).then_some(8),
            Self::Volume(target) if (value - target).abs() < 0.0001 => None,
            Self::Volume(target) => Some(if value < target { 5 } else { 6 }),
        }
    }
}

impl App {
    // GIO property setters are synchronous; reserve the session before spawning work.
    pub(super) fn adjust_ams(
        self: &Rc<Self>,
        device: &str,
        media: &Rc<Media>,
        adjustment: Adjustment,
    ) -> bool {
        if !self.enabled("AMS")
            || !media.alive.get()
            || media.remote.is_none()
            || media.update.is_none()
        {
            return false;
        }
        let Some(value) = adjustment.value(media) else {
            return false;
        };
        let Some(command) = adjustment.command(value) else {
            return true;
        };
        if !media.commands.borrow().contains(&command) || media.busy.replace(true) {
            return false;
        }
        self.refresh();
        let app = self.clone();
        let media = media.clone();
        let device = device.to_string();
        spawn(async move {
            let result = app.run_ams_adjustment(&media, adjustment).await;
            *media.error.borrow_mut() = result.as_ref().err().map(ToString::to_string);
            app.finish_ams(&device, &media).await;
            result
        });
        true
    }

    async fn run_ams_adjustment(&self, media: &Media, adjustment: Adjustment) -> Result<()> {
        let app_name = media.metadata.borrow().get(&(0, 0)).cloned();
        let check = || -> Result<()> {
            media.check_alive()?;
            if !self.enabled("AMS") || media.metadata.borrow().get(&(0, 0)).cloned() != app_name {
                return Err("AMS player changed during adjustment".into());
            }
            Ok(())
        };
        let deadline = Instant::now() + Duration::from_secs(4);
        let limit = if matches!(adjustment, Adjustment::Volume(_)) {
            32
        } else {
            3
        };
        for _ in 0..limit {
            check()?;
            let before = adjustment.value(media).ok_or("AMS state is unavailable")?;
            let Some(command) = adjustment.command(before) else {
                return Ok(());
            };
            if !media.commands.borrow().contains(&command) {
                return Err("AMS command is unsupported".into());
            }
            let link = media.remote.as_ref().ok_or("AMS remote is unavailable")?;
            futures_lite::future::race(link.write(&self.system, &[command]), async {
                glib::timeout_future(Duration::from_millis(750)).await;
                Err("AMS command timed out".into())
            })
            .await?;
            let feedback_deadline = deadline.min(Instant::now() + Duration::from_millis(750));
            loop {
                check()?;
                let after = adjustment.value(media).ok_or("AMS state is unavailable")?;
                if after != before {
                    if let Adjustment::Volume(target) = adjustment {
                        if (before < target) != (after < target) {
                            // Stop at the nearest hardware step, without oscillating around the target.
                            if (before - target).abs() < (after - target).abs() {
                                let reverse = if command == 5 { 6 } else { 5 };
                                if !media.commands.borrow().contains(&reverse) {
                                    return Ok(());
                                }
                                futures_lite::future::race(
                                    link.write(&self.system, &[reverse]),
                                    async {
                                        glib::timeout_future(Duration::from_millis(750)).await;
                                        Err("AMS command timed out".into())
                                    },
                                )
                                .await?;
                                let until = Instant::now() + Duration::from_millis(750);
                                while adjustment.value(media) == Some(after) {
                                    check()?;
                                    if Instant::now() >= until {
                                        return Err(
                                            "AMS player did not confirm the volume correction"
                                                .into(),
                                        );
                                    }
                                    glib::timeout_future(Duration::from_millis(25)).await;
                                }
                                check()?;
                            }
                            return Ok(());
                        }
                    }
                    break;
                }
                if Instant::now() >= feedback_deadline {
                    return Err("AMS player did not report a changed state".into());
                }
                glib::timeout_future(Duration::from_millis(25)).await;
            }
            if Instant::now() >= deadline {
                return Err("AMS adjustment timed out".into());
            }
        }
        if adjustment
            .value(media)
            .is_some_and(|value| adjustment.command(value).is_none())
        {
            Ok(())
        } else {
            Err("AMS player did not reach the requested state".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_targets_and_selects_relative_commands() {
        assert!(Adjustment::parse("LoopStatus", &"invalid".to_variant()).is_none());
        assert!(Adjustment::parse("Volume", &f64::NAN.to_variant()).is_none());
        assert!(Adjustment::parse("Volume", &f64::INFINITY.to_variant()).is_none());
        assert!(matches!(
            Adjustment::parse("Volume", &(-2.0f64).to_variant()),
            Some(Adjustment::Volume(0.0))
        ));
        assert!(matches!(
            Adjustment::parse("Volume", &2.0f64.to_variant()),
            Some(Adjustment::Volume(1.0))
        ));
        assert_eq!(Adjustment::Repeat(1).command(1.0), None);
        assert_eq!(Adjustment::Repeat(1).command(2.0), Some(7));
        assert_eq!(Adjustment::Shuffle(true).command(2.0), None);
        assert_eq!(Adjustment::Shuffle(false).command(2.0), Some(8));
        assert_eq!(Adjustment::Volume(0.5).command(0.4), Some(5));
        assert_eq!(Adjustment::Volume(0.5).command(0.6), Some(6));
        assert_eq!(Adjustment::Volume(0.5).command(0.5), None);
    }
}
