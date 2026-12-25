//! What plays next. Everything here is plain logic, without the interface or a disk.
use super::names::Name;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    pub(super) fn turned(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

pub(super) struct Item {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub label: Name,
}

#[derive(Default)]
pub(super) struct Playlist {
    items: Vec<Item>,
    current: Option<u64>,
    next_id: u64,
    /// With shuffle: what is still to come, the next one last. `None` before the first draw.
    bag: Option<Vec<u64>>,
    /// With shuffle: what was played before, so "previous" really goes back.
    past: Vec<u64>,
}

pub(super) fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// A random order. Only has to look random, so the seed of the standard hash maps is enough.
fn shuffle(ids: &mut [u64]) {
    use std::hash::{BuildHasher, RandomState};
    let dice = RandomState::new();
    for i in (1..ids.len()).rev() {
        let at = dice.hash_one(i) % (i as u64 + 1);
        ids.swap(i, at as usize);
    }
}

impl Playlist {
    pub(super) fn items(&self) -> &[Item] {
        &self.items
    }

    pub(super) fn current(&self) -> Option<usize> {
        let id = self.current?;
        self.items.iter().position(|i| i.id == id)
    }

    fn new_item(&mut self, path: PathBuf) -> Item {
        self.next_id += 1;
        Item {
            id: self.next_id,
            name: file_name(&path),
            label: Name::of(&path),
            path,
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self {
            next_id: self.next_id,
            ..Self::default()
        };
    }

    /// Starts a new list with the first file as the one that plays.
    pub(super) fn set(&mut self, files: Vec<PathBuf>) {
        self.clear();
        for path in files {
            let item = self.new_item(path);
            self.items.push(item);
        }
        self.current = self.items.first().map(|i| i.id);
    }

    /// Puts the other videos of the folder around the one that plays.
    pub(super) fn surround(&mut self, of: &Path, files: Vec<PathBuf>) {
        let alone = self.items.len() == 1 && self.items[0].path == of;
        let Some(at) = files.iter().position(|f| f == of).filter(|_| alone) else {
            return;
        };
        let playing = self.items.remove(0);
        for path in files {
            let item = self.new_item(path);
            self.items.push(item);
        }
        self.items[at] = playing;
        self.bag = None;
    }

    /// Makes this file the one that plays.
    pub(super) fn begin_with(&mut self, path: &Path) {
        if let Some(item) = self.items.iter().find(|i| i.path == path) {
            self.current = Some(item.id);
        }
    }

    /// Makes these files the whole list. What plays goes on.
    pub(super) fn replace_others(&mut self, files: Vec<PathBuf>) {
        let playing = self.current().map(|at| self.items[at].path.clone());
        let id = self.current;
        self.set(files);
        self.current = None;
        let Some(item) = self
            .items
            .iter_mut()
            .find(|i| Some(&i.path) == playing.as_ref())
        else {
            return;
        };
        item.id = id.unwrap_or(item.id);
        self.current = Some(item.id);
    }

    pub(super) fn add(&mut self, files: Vec<PathBuf>) {
        for path in files {
            if self.items.iter().any(|i| i.path == path) {
                continue;
            }
            let item = self.new_item(path);
            if let Some(bag) = &mut self.bag {
                bag.insert(0, item.id);
            }
            self.items.push(item);
        }
    }

    /// Takes one out. It keeps playing if it is the one that plays.
    pub(super) fn remove(&mut self, index: usize) {
        if index < self.items.len() {
            let gone = self.items.remove(index).id;
            if let Some(bag) = &mut self.bag {
                bag.retain(|id| *id != gone);
            }
            self.past.retain(|id| *id != gone);
        }
    }

    /// Moves one so that it stands before the one that is at `to` now.
    pub(super) fn move_before(&mut self, from: usize, to: usize) {
        if from >= self.items.len() || to > self.items.len() {
            return;
        }
        let item = self.items.remove(from);
        self.items.insert(if to > from { to - 1 } else { to }, item);
    }

    /// Makes `index` the one that plays.
    pub(super) fn go(&mut self, index: usize) -> Option<PathBuf> {
        let item = self.items.get(index)?;
        if let Some(before) = self.current.filter(|id| *id != item.id) {
            self.past.push(before);
        }
        self.current = Some(item.id);
        if let Some(bag) = &mut self.bag {
            bag.retain(|id| *id != item.id);
        }
        Some(item.path.clone())
    }

    pub(super) fn forget_order(&mut self) {
        self.bag = None;
        self.past.clear();
    }

    /// The one after this. `None` at the end of the list.
    pub(super) fn after(&mut self, repeat: Repeat, shuffled: bool) -> Option<usize> {
        if self.items.is_empty() {
            return None;
        }
        if !shuffled {
            let next = match self.current() {
                Some(at) => at + 1,
                None => 0,
            };
            if next < self.items.len() {
                return Some(next);
            }
            return (repeat != Repeat::Off).then_some(0);
        }
        let empty = self.bag.as_ref().is_none_or(Vec::is_empty);
        if self.bag.is_none() || (empty && repeat != Repeat::Off) {
            let mut ids: Vec<u64> = self.items.iter().map(|i| i.id).collect();
            ids.retain(|id| Some(*id) != self.current);
            shuffle(&mut ids);
            self.bag = Some(ids);
        }
        let next = *self.bag.as_ref()?.last()?;
        self.items.iter().position(|i| i.id == next)
    }

    /// The one before this. `None` at the start of the list.
    pub(super) fn before(&mut self, repeat: Repeat, shuffled: bool) -> Option<usize> {
        if shuffled {
            let last = self.past.pop()?;
            let at = self.items.iter().position(|i| i.id == last)?;
            // Going back is not one more step forward: what plays now comes again next.
            if let (Some(bag), Some(now)) = (&mut self.bag, self.current) {
                bag.push(now);
            }
            self.current = None;
            return Some(at);
        }
        match self.current()? {
            0 => (repeat == Repeat::All && self.items.len() > 1).then(|| self.items.len() - 1),
            at => Some(at - 1),
        }
    }

    /// Whether "next" and "previous" lead anywhere, for the look of the buttons.
    pub(super) fn has_neighbours(&self, repeat: Repeat, shuffled: bool) -> (bool, bool) {
        let many = self.items.len() > 1;
        let at = self.current();
        let last = at.is_some_and(|at| at + 1 == self.items.len());
        let drawn = self.bag.as_ref().is_none_or(|bag| !bag.is_empty());
        if shuffled {
            let next = many && (drawn || repeat != Repeat::Off);
            (!self.past.is_empty(), next)
        } else {
            let round = many && repeat != Repeat::Off;
            (
                at.is_some_and(|at| at > 0) || (many && repeat == Repeat::All),
                (at.is_none() && !self.items.is_empty()) || (many && !last) || round,
            )
        }
    }
}
