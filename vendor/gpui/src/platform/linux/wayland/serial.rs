use collections::HashMap;

#[derive(Debug, Hash, PartialEq, Eq)]
pub(crate) enum SerialKind {
    DataDevice,
    InputMethod,
    MouseEnter,
    MousePress,
    Selection,
}

#[derive(Debug)]
struct SerialData {
    serial: u32,
}

impl SerialData {
    fn new(value: u32) -> Self {
        Self { serial: value }
    }
}

#[derive(Debug)]
/// Helper for tracking of different serial kinds.
pub(crate) struct SerialTracker {
    serials: HashMap<SerialKind, SerialData>,
}

impl SerialTracker {
    pub fn new() -> Self {
        Self {
            serials: HashMap::default(),
        }
    }

    pub fn update(&mut self, kind: SerialKind, value: u32) {
        self.serials.insert(kind, SerialData::new(value));
    }

    /// Returns the latest tracked serial of the provided [`SerialKind`]
    ///
    /// Will return 0 if not tracked.
    pub fn get(&self, kind: SerialKind) -> u32 {
        self.tracked_serial(kind).unwrap_or(0)
    }

    /// Returns the last keyboard or pointer button serial for setting a selection.
    pub fn selection_serial(&self) -> Option<u32> {
        self.tracked_serial(SerialKind::Selection)
    }

    fn tracked_serial(&self, kind: SerialKind) -> Option<u32> {
        self.serials.get(&kind).map(|data| data.serial)
    }
}

#[cfg(test)]
mod tests {
    use super::{SerialKind, SerialTracker};

    #[test]
    fn selection_uses_the_most_recent_input_serial_even_at_rollover() {
        let mut tracker = SerialTracker::new();
        assert_eq!(tracker.selection_serial(), None);

        tracker.update(SerialKind::Selection, u32::MAX);
        tracker.update(SerialKind::MouseEnter, 0);
        assert_eq!(tracker.selection_serial(), Some(u32::MAX));

        tracker.update(SerialKind::Selection, 0);
        assert_eq!(tracker.selection_serial(), Some(0));
    }
}
