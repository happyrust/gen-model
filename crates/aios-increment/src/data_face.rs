#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMode {
    Mem,
    RocksDb,
}

impl StoreMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mem => "mem",
            Self::RocksDb => "rocksdb",
        }
    }

    pub fn is_durable(self) -> bool {
        matches!(self, Self::RocksDb)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataFace {
    Ingest,
    ReadThrough,
}

impl DataFace {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ingest => "ingest",
            Self::ReadThrough => "read-through",
        }
    }

    pub fn is_read_through(self) -> bool {
        matches!(self, Self::ReadThrough)
    }
}
