//! Tracks bound PS/CS target-shader state across draws, dispatches, and `ClearState`.
use std::collections::HashMap;

#[derive(Default)]
pub struct NoShaderState {
    on: HashMap<(usize, bool), bool>,
}

impl NoShaderState {
    pub fn set_ps(&mut self, context: usize, is_target: bool) {
        self.on.insert((context, false), is_target);
    }

    pub fn set_cs(&mut self, context: usize, is_target: bool) {
        self.on.insert((context, true), is_target);
    }

    pub fn clear_state(&mut self, context: usize) {
        self.on.remove(&(context, false));
        self.on.remove(&(context, true));
    }

    pub fn should_drop(&self, context: usize, is_compute: bool) -> bool {
        self.on.get(&(context, is_compute)) == Some(&true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_state_resets_ps_and_cs_only_for_that_context() {
        let mut s = NoShaderState::default();
        s.set_ps(0, true);
        s.set_cs(0, true);
        s.set_ps(1, true);
        s.set_cs(1, true);
        assert!(s.should_drop(0, false));
        assert!(s.should_drop(0, true));

        // Clearing context 0 must stop dropping subsequent draws/dispatches on context 0
        // without disturbing bindings on context 1.
        s.clear_state(0);
        assert!(!s.should_drop(0, false), "PS target must clear on ClearState");
        assert!(!s.should_drop(0, true), "CS target must clear on ClearState");
        assert!(s.should_drop(1, false), "other context PS must remain bound");
        assert!(s.should_drop(1, true), "other context CS must remain bound");

        // Rebinding the target shader after ClearState resumes dropping.
        s.set_ps(0, true);
        assert!(s.should_drop(0, false));
        assert!(!s.should_drop(0, true));
    }
}
