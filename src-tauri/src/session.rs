use crate::{Reply, chat, next_label};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
    pub fullscreen: bool,
}

impl Bounds {
    /// Leave enough of the title bar in a monitor's logical work area to drag it.
    pub fn reachable(&self, (x, y, width, height): (f64, f64, f64, f64)) -> bool {
        self.y >= y
            && self.y + 24.0 <= y + height
            && self.x + self.width >= x + 64.0
            && self.x <= x + width - 64.0
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedWindow {
    pub projects: Vec<String>,
    pub active: Option<String>,
    pub ui: serde_json::Value,
    pub bounds: Option<Bounds>,
    pub focused: bool,
    #[serde(skip)]
    pub label: String,
    #[serde(skip)]
    pub missing: Vec<String>,
    #[serde(skip)]
    destroyed: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Session {
    version: u32,
    windows: Vec<SavedWindow>,
    #[serde(skip)]
    quitting: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            version: 1,
            windows: vec![],
            quitting: false,
        }
    }
}

impl Session {
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join("session.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|s| s.version == 1)
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> Reply<()> {
        chat::write_private(
            &dir.join("session.json"),
            &serde_json::to_vec(self).map_err(|e| e.to_string())?,
        )
    }

    /// Resolve saved paths before applying the already canonical command-line folder.
    pub fn plan(&mut self, resolve: impl Fn(&str) -> Option<String>, folder: Option<String>) {
        let mut missing = Vec::new();
        for w in &mut self.windows {
            let active = w.active.take();
            for path in std::mem::take(&mut w.projects) {
                if let Some(root) = resolve(&path) {
                    if active.as_ref() == Some(&path) {
                        w.active = Some(root.clone());
                    }
                    if !w.projects.contains(&root) {
                        w.projects.push(root);
                    }
                } else {
                    w.missing.push(path);
                }
            }
            w.active = w.active.take().or_else(|| w.projects.first().cloned());
        }
        if self.windows.is_empty() {
            self.windows.push(SavedWindow::default());
        }
        let keep_first = self.windows.iter().all(|w| w.projects.is_empty());
        let mut first = true;
        self.windows.retain_mut(|w| {
            let keep = (first && keep_first) || !w.projects.is_empty();
            first = false;
            if !keep {
                missing.append(&mut w.missing);
            }
            keep
        });
        self.windows[0].missing.extend(missing);

        let mut focus = self.windows.iter().position(|w| w.focused).unwrap_or(0);
        if let Some(path) = folder {
            focus = self
                .windows
                .iter()
                .position(|w| w.projects.contains(&path))
                .unwrap_or_else(|| {
                    if !self.windows[0].projects.is_empty() {
                        self.windows.push(SavedWindow::default());
                    }
                    let index = self.windows.len() - 1;
                    self.windows[index].projects.push(path.clone());
                    index
                });
            self.windows[focus].active = Some(path);
        }
        let mut labels = Vec::new();
        for (index, w) in self.windows.iter_mut().enumerate() {
            w.focused = index == focus;
            w.label = if index == 0 {
                "main".into()
            } else {
                next_label(labels.iter().map(String::as_str))
            };
            labels.push(w.label.clone());
        }
    }

    pub fn build_order(&self) -> Vec<SavedWindow> {
        let mut windows = self.windows.clone();
        windows.sort_by_key(|w| w.focused);
        windows
    }

    /// A new window, labelled unlike those in the session and `used`.
    pub fn add(&mut self, used: &[String], path: Option<String>) -> SavedWindow {
        let known = self.windows.iter().map(|w| &w.label);
        let label = next_label(known.chain(used).map(String::as_str));
        let w = SavedWindow {
            label,
            projects: path.iter().cloned().collect(),
            active: path,
            ..Default::default()
        };
        self.windows.push(w.clone());
        self.windows
            .sort_by_key(|w| w.label.trim_start_matches('w').parse::<u32>().unwrap_or(1));
        w
    }

    pub fn live(&mut self, label: &str) -> Option<&mut SavedWindow> {
        self.windows
            .iter_mut()
            .find(|w| w.label == label && !w.destroyed)
    }

    /// Notes where a window is; false if nothing changed.
    pub fn moved(&mut self, label: &str, mut bounds: Bounds) -> bool {
        let Some(w) = self.live(label) else {
            return false;
        };
        // The size to go back to is the one before it filled the screen.
        if let Some(old) = &w.bounds
            && (bounds.maximized || bounds.fullscreen)
        {
            bounds = Bounds {
                maximized: bounds.maximized,
                fullscreen: bounds.fullscreen,
                ..old.clone()
            };
        }
        let changed = w.bounds.as_ref() != Some(&bounds);
        w.bounds = Some(bounds);
        changed
    }

    pub fn focus(&mut self, label: &str) {
        if !self.quitting && self.live(label).is_some() {
            for w in &mut self.windows {
                w.focused = w.label == label;
            }
        }
    }

    pub fn destroy(&mut self, label: &str) {
        if let Some(w) = self.live(label) {
            w.destroyed = true;
        }
        if !self.quitting && self.windows.iter().any(|w| !w.destroyed) {
            self.windows.retain(|w| !w.destroyed);
        }
    }

    pub fn quit(&mut self) {
        self.quitting = true;
    }

    pub fn cancel(&mut self) {
        if self.quitting {
            self.quitting = false;
            self.windows.retain(|w| !w.destroyed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(json: &str) -> Session {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn private_round_trip_and_corruption() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert!(Session::load(dir).windows.is_empty());
        let s = saved(
            r#"{"windows":[{"projects":["a"],"active":"a","ui":{"draft":"secret"},"bounds":{"x":-12.5},"focused":true}]}"#,
        );
        s.save(dir).unwrap();
        assert_eq!(
            serde_json::to_value(Session::load(dir)).unwrap(),
            serde_json::to_value(s).unwrap()
        );
        std::fs::write(dir.join("session.json"), b"{").unwrap();
        assert!(Session::load(dir).windows.is_empty());
    }

    #[test]
    fn missing_and_empty_windows() {
        let mut s = saved(
            r#"{"windows":[{},{"projects":["gone"]},{"projects":["a","b","c"],"active":"b"}]}"#,
        );
        s.plan(|p| matches!(p, "a" | "c").then(|| p.to_owned()), None);
        assert_eq!(s.windows.len(), 1);
        let w = &s.windows[0];
        assert_eq!(w.projects, ["a", "c"]);
        assert_eq!(w.active.as_deref(), Some("a"));
        assert_eq!(w.missing, ["b", "gone"]);
        s.plan(|_| None, None);
        assert_eq!(s.windows[0].missing, ["b", "gone", "a", "c"]);
    }

    #[test]
    fn startup_folder() {
        let original =
            saved(r#"{"windows":[{"projects":["a"],"focused":true},{"projects":["b","c"]}]}"#);
        for (mut s, path, count, label) in [
            (original.clone(), "c", 2, "w2"),
            (original, "d", 3, "w3"),
            (Session::default(), "e", 1, "main"),
        ] {
            s.plan(|p| Some(p.to_owned()), Some(path.into()));
            assert_eq!(s.windows.len(), count);
            let w = s.build_order().pop().unwrap();
            assert!(w.focused);
            assert_eq!(w.label, label);
            assert_eq!(w.active.as_deref(), Some(path));
        }
    }

    #[test]
    fn title_bar_on_screen() {
        let b = Bounds {
            x: -900.,
            y: 30.,
            width: 1000.,
            ..Default::default()
        };
        assert!(b.reachable((-1200., 0., 1200., 800.)));
        assert!(b.reachable((0., 0., 1200., 800.)));
        assert!(!b.reachable((200., 0., 1200., 800.)));
        assert!(!b.reachable((0., 100., 1200., 800.)));
    }

    #[test]
    fn a_maximized_window_keeps_its_normal_size() {
        let mut s = Session::default();
        let label = s.add(&["main".into()], None).label;
        assert_eq!(label, "w2");
        let normal = Bounds {
            x: 40.,
            width: 1000.,
            ..Default::default()
        };
        assert!(s.moved(&label, normal.clone()));
        assert!(!s.moved(&label, normal.clone()));
        let full = Bounds {
            width: 3000.,
            maximized: true,
            ..Default::default()
        };
        assert!(s.moved(&label, full));
        let kept = s.windows[0].bounds.clone().unwrap();
        assert!(kept.maximized);
        assert_eq!((kept.x, kept.width), (normal.x, normal.width));
        assert!(!s.moved("w9", normal));
    }

    #[test]
    fn close_last_and_cancel_quit() {
        let mut s = saved(r#"{"windows":[{"projects":["a"]},{"projects":["b"]}]}"#);
        s.plan(|p| Some(p.to_owned()), None);
        let mut normal = s.clone();
        normal.destroy("main");
        assert_eq!(normal.windows.len(), 1);
        normal.destroy("w2");
        assert_eq!(normal.windows[0].projects, ["b"]);
        assert!(normal.live("w2").is_none());
        s.quit();
        s.destroy("main");
        assert!(s.live("main").is_none());
        s.live("w2").unwrap().ui = true.into();
        let mut quitting = s.clone();
        quitting.destroy("w2");
        assert_eq!(quitting.windows.len(), 2);
        s.cancel();
        assert_eq!(s.windows.len(), 1);
        assert_eq!(s.windows[0].ui, true);
    }
}
