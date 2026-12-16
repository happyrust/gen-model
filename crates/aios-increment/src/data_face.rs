#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMode {
    Mem,
    RocksDb,
    SurrealKv,
}

impl StoreMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mem => "mem",
            Self::RocksDb => "rocksdb",
            Self::SurrealKv => "surrealkv",
        }
    }

    pub fn is_durable(self) -> bool {
        matches!(self, Self::RocksDb | Self::SurrealKv)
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

#[cfg(test)]
mod tests {
    use super::StoreMode;

    #[test]
    fn only_external_engines_are_durable() {
        for (mode, name, durable) in [
            (StoreMode::Mem, "mem", false),
            (StoreMode::RocksDb, "rocksdb", true),
            (StoreMode::SurrealKv, "surrealkv", true),
        ] {
            assert_eq!(mode.as_str(), name);
            assert_eq!(mode.is_durable(), durable);
        }
    }
}
