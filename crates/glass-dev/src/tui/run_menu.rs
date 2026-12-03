#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RunTarget {
    Command(String),
    Tests {
        suite: String,
        filter: Option<String>,
        rerun: bool,
        supports_filter: Option<crate::testing::TestFramework>,
    },
    Debug(String),
}

impl RunTarget {
    pub fn label(&self) -> String {
        match self {
            Self::Command(name) => format!("Run command {name}"),
            Self::Tests {
                suite,
                filter,
                rerun,
                ..
            } => {
                let verb = if *rerun { "Rerun" } else { "Run" };
                match filter {
                    Some(filter) => format!("{verb} {suite} tests matching {filter}"),
                    None => format!("{verb} {suite} test suite"),
                }
            }
            Self::Debug(name) => format!("Debug {name}"),
        }
    }
}

#[derive(Default)]
pub(super) struct RunMenu {
    pub open: bool,
    pub rows: Vec<RunTarget>,
    pub selection: usize,
}

impl RunMenu {
    pub fn move_selection(&mut self, delta: isize) {
        self.selection = self
            .selection
            .saturating_add_signed(delta)
            .min(self.rows.len().saturating_sub(1));
    }
}
mod test_cursor;
pub(super) use test_cursor::script_test_at;
