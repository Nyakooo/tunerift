use super::{App, Duration, Instant, Station};

#[derive(Default)]
pub(super) struct Reconnect {
    attempts: usize,
    pub(super) due: Option<Instant>,
}

impl App {
    pub(super) fn playback_selection(&self) -> Option<Station> {
        if self.selection_explicit {
            self.selected_station().cloned()
        } else {
            self.config
                .last_station
                .as_ref()
                .map(|last| {
                    self.stations
                        .iter()
                        .find(|station| station.id == last.id)
                        .unwrap_or(last)
                        .clone()
                })
                .or_else(|| self.selected_station().cloned())
        }
    }
    pub(crate) fn playback_route(&self) -> usize {
        if self.selection_explicit || self.config.last_station.is_none() {
            self.route
        } else {
            self.config.last_route
        }
    }
    pub fn start(&mut self, station: Station, route: usize) {
        if station.urls.is_empty() {
            self.note("电台没有播放地址");
            return;
        }
        self.config.last_station = Some(station);
        self.config.last_route = route;
        self.dirty = true;
        self.reconnect = Reconnect::default();
        self.connect_last();
    }
    fn connect_last(&mut self) {
        let Some(station) = &self.config.last_station else {
            self.stop_playback();
            return;
        };
        if station.urls.is_empty() {
            self.stop_playback();
            return;
        }
        let route = self.config.last_route.min(station.urls.len() - 1);
        self.config.last_route = route;
        self.connecting = true;
        self.playing = false;
        self.player.play(
            station.urls[route].clone(),
            self.config.proxy.clone(),
            self.audio_tx.clone(),
        );
        self.note(format!("正在连接 {} / 线路 {}…", station.name, route + 1));
    }

    pub(super) fn change_route(&mut self) {
        let Some(station) = self.playback_selection() else {
            return;
        };
        let count = station.urls.len();
        if count == 0 {
            self.note("电台没有播放地址");
            return;
        }
        self.route = (self.playback_route().min(count - 1) + 1) % count;
        if self.playing || self.connecting {
            self.start(station, self.route);
        } else {
            if self
                .config
                .last_station
                .as_ref()
                .is_some_and(|last| last.id == station.id)
            {
                self.config.last_route = self.route;
                self.dirty = true;
            }
            self.note(format!("已选择线路 {} / {}", self.route + 1, count));
        }
    }

    pub(super) fn stop_playback(&mut self) {
        self.reconnect = Reconnect::default();
        self.player.stop();
        self.playing = false;
        self.connecting = false;
        self.note("已停止");
    }

    pub(super) fn tick_playback(&mut self) -> bool {
        let mut changed = false;
        while let Ok(event) = self.audio_rx.try_recv() {
            if event.generation != self.player.generation {
                continue;
            }
            changed = true;
            self.connecting = false;
            match event.result {
                Ok(message) => {
                    self.playing = true;
                    self.note(message);
                }
                Err(error) => {
                    let interrupted = self.playing || self.reconnect.attempts > 0;
                    self.playing = false;
                    if self.config.auto_reconnect
                        && interrupted
                        && let Some(&seconds) = [1, 2, 4].get(self.reconnect.attempts)
                    {
                        self.reconnect.attempts += 1;
                        self.reconnect.due = Some(Instant::now() + Duration::from_secs(seconds));
                        self.connecting = true;
                        self.note(format!(
                            "直播中断，{} 秒后重连（{}/3）",
                            seconds, self.reconnect.attempts
                        ));
                    } else {
                        self.note(format!("播放停止：{error} [Enter 重试 / R 换线 / S 换源]"));
                    }
                }
            }
        }
        if self.reconnect.due.is_some_and(|due| Instant::now() >= due) {
            self.reconnect.due = None;
            self.connect_last();
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::Action, audio::AudioEvent, config::Config};

    fn interrupted(app: &mut App) {
        app.audio_tx
            .send(AudioEvent {
                generation: app.player.generation,
                result: Err("stream ended".into()),
            })
            .unwrap();
        assert!(app.tick_playback());
    }

    #[test]
    fn reconnect_requires_opt_in_and_previous_playback_and_is_bounded() {
        let mut app = App::new(Config::default(), "unused".into());
        app.playing = true;
        interrupted(&mut app);
        assert!(!app.connecting);
        app.action(Action::SettingsRow(13));
        interrupted(&mut app);
        assert!(!app.connecting);
        app.playing = true;
        for seconds in [1, 2, 4] {
            let now = Instant::now();
            interrupted(&mut app);
            assert!(app.connecting && !app.playing);
            assert!(app.reconnect.due.take().unwrap() >= now + Duration::from_secs(seconds));
        }
        interrupted(&mut app);
        assert!(!app.connecting);
        assert!(app.reconnect.due.is_none());
    }

    #[test]
    fn reconnect_keeps_route_and_stop_cancels_wait_and_late_events() {
        let mut app = App::new(
            Config {
                last_station: Some(Station {
                    urls: vec!["invalid:a".into(), "invalid:b".into()],
                    ..Default::default()
                }),
                last_route: 1,
                auto_reconnect: true,
                ..Default::default()
            },
            "unused".into(),
        );
        app.playing = true;
        interrupted(&mut app);
        app.reconnect.due = Some(Instant::now());
        assert!(app.tick_playback());
        assert!(app.connecting);
        assert_eq!(app.config.last_route, 1);
        let generation = app.player.generation;
        let deadline = Instant::now() + Duration::from_secs(3);
        while app.reconnect.due.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            app.tick_playback();
        }
        assert!(app.reconnect.due.is_some());
        app.action(Action::Play);
        app.audio_tx
            .send(AudioEvent {
                generation,
                result: Ok("late".into()),
            })
            .unwrap();
        app.tick_playback();
        assert!(!app.playing && !app.connecting);
        assert!(app.reconnect.due.is_none());
    }
}
