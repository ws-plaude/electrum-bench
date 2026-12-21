//! What the repeats of a cell spread over.

/// The median, min and max of one quantity over the repeats of a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spread {
    pub min: u64,
    pub median: u64,
    pub max: u64,
}

impl Spread {
    /// `None` when there is no value.
    pub fn of(values: impl IntoIterator<Item = u64>) -> Option<Self> {
        let mut values: Vec<u64> = values.into_iter().collect();
        values.sort_unstable();
        let (&min, &max) = (values.first()?, values.last()?);
        Some(Self {
            min,
            median: values[values.len() / 2],
            max,
        })
    }

    pub fn is_stable(&self) -> bool {
        self.min == self.max
    }
}
