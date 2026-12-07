pub use aios_increment::tx_limits::{
    DATA_TX_ELEMENTS_DEFAULT, DATA_TX_MAX_BYTES_DEFAULT, DATA_TX_MAX_WRITE_ROWS_DEFAULT,
    DataTxLimits,
};

pub fn data_tx_limits() -> DataTxLimits {
    let (max_bytes, max_write_rows, elements) = crate::options::data_tx_limits_config();
    DataTxLimits::from_config(max_bytes, max_write_rows, elements)
}
