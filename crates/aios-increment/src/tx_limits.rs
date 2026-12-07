pub const DATA_TX_MAX_BYTES_DEFAULT: usize = 2 * 1024 * 1024;
pub const DATA_TX_MAX_WRITE_ROWS_DEFAULT: u64 = 5000;
pub const DATA_TX_ELEMENTS_DEFAULT: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct DataTxLimits {
    pub max_bytes: usize,
    pub max_write_rows: u64,
    pub elements: usize,
}

impl Default for DataTxLimits {
    fn default() -> Self {
        Self {
            max_bytes: DATA_TX_MAX_BYTES_DEFAULT,
            max_write_rows: DATA_TX_MAX_WRITE_ROWS_DEFAULT,
            elements: DATA_TX_ELEMENTS_DEFAULT,
        }
    }
}

impl DataTxLimits {
    pub fn from_config(
        max_bytes: Option<u64>,
        max_write_rows: Option<u64>,
        elements: Option<u64>,
    ) -> Self {
        let defaults = Self::default();
        Self {
            max_bytes: max_bytes
                .filter(|value| *value > 0)
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or(defaults.max_bytes),
            max_write_rows: max_write_rows
                .filter(|value| *value > 0)
                .unwrap_or(defaults.max_write_rows),
            elements: elements
                .filter(|value| *value > 0)
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or(defaults.elements),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_rocksdb_caliber_not_the_staging_one() {
        let limits = DataTxLimits::default();
        assert_eq!(limits.max_bytes, 2 * 1024 * 1024);
        assert_eq!(limits.max_write_rows, 5000);
        assert_eq!(limits.elements, 1000);
    }

    #[test]
    fn zero_and_missing_fall_back_to_defaults() {
        assert_eq!(
            DataTxLimits::from_config(None, None, None),
            DataTxLimits::default()
        );
        assert_eq!(
            DataTxLimits::from_config(Some(0), Some(0), Some(0)),
            DataTxLimits::default()
        );
        let custom = DataTxLimits::from_config(Some(1024), Some(7), Some(3));
        assert_eq!(
            (custom.max_bytes, custom.max_write_rows, custom.elements),
            (1024, 7, 3)
        );
    }
}
