//! Complete discovery results are published atomically. A locator pins this view across I/O.
use super::{CataDependencyFile, DependencyIdentityFile, resolve_locator_fingerprint};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, RwLock},
};

#[derive(Debug, Default, Clone)]
pub(crate) struct DependencyScan {
    pub(crate) catalogue: Vec<CataDependencyFile>,
    pub(crate) identities: Vec<DependencyIdentityFile>,
    pub(crate) version: u64,
}

static SCAN: LazyLock<RwLock<Arc<DependencyScan>>> = LazyLock::new(Default::default);

pub(crate) fn dependency_scan_snapshot() -> Arc<DependencyScan> {
    Arc::clone(
        &SCAN
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

impl DependencyScan {
    pub(crate) fn fingerprints(&self) -> HashMap<PathBuf, String> {
        let mut out = HashMap::new();
        for f in &self.catalogue {
            out.insert(f.path.clone(), f.fingerprint.clone());
        }
        for f in &self.identities {
            out.entry(f.path.clone())
                .or_insert_with(|| f.fingerprint.clone());
        }
        out
    }
}

type Fingerprints = HashMap<PathBuf, String>;

fn selected(
    entries: impl IntoIterator<Item = (String, u32, PathBuf)>,
    fp: Option<&Fingerprints>,
) -> Vec<CataDependencyFile> {
    let mut out: Vec<_> = entries
        .into_iter()
        .map(|(project, dbnum, path)| CataDependencyFile {
            project,
            dbnum,
            fingerprint: resolve_locator_fingerprint(&path, fp),
            path,
        })
        .collect();
    out.sort_by(|a, b| (a.dbnum, &a.project, &a.path).cmp(&(b.dbnum, &b.project, &b.path)));
    out
}
fn identities(
    entries: impl IntoIterator<Item = (String, u32, String, PathBuf)>,
    fp: Option<&Fingerprints>,
) -> Vec<DependencyIdentityFile> {
    let mut out: Vec<_> = entries
        .into_iter()
        .map(|(project, dbnum, db_type, path)| DependencyIdentityFile {
            project,
            dbnum,
            db_type,
            fingerprint: resolve_locator_fingerprint(&path, fp),
            path,
        })
        .collect();
    out.sort_by(|a, b| {
        (a.dbnum, &a.project, &a.db_type, &a.path).cmp(&(b.dbnum, &b.project, &b.db_type, &b.path))
    });
    out
}

pub(crate) struct DependencyScanUpdate {
    catalogue: Option<Vec<CataDependencyFile>>,
    identities: Option<Vec<DependencyIdentityFile>>,
    expected_version: Option<u64>,
}

pub(crate) struct InstalledScan {
    pub(crate) catalogue_version: u64,
    pub(crate) view: Arc<DependencyScan>,
}

impl DependencyScanUpdate {
    pub(crate) fn scanned(
        files: impl IntoIterator<Item = (String, u32, PathBuf)>,
        ids: impl IntoIterator<Item = (String, u32, String, PathBuf)>,
        fingerprints: &Fingerprints,
    ) -> Self {
        Self {
            catalogue: Some(selected(files, Some(fingerprints))),
            identities: Some(identities(ids, Some(fingerprints))),
            expected_version: None,
        }
    }

    /// A changed-file sweep may refresh fingerprints, never put superseded file choices back.
    pub(crate) fn refreshed(view: &DependencyScan, fresh: Fingerprints) -> Self {
        let mut next = Self {
            catalogue: None,
            identities: None,
            expected_version: Some(view.version),
        };
        if !fresh.is_empty() {
            let mut catalogue = view.catalogue.clone();
            let mut ids = view.identities.clone();
            for f in &mut catalogue {
                if let Some(fp) = fresh.get(&f.path) {
                    f.fingerprint.clone_from(fp);
                }
            }
            for f in &mut ids {
                if let Some(fp) = fresh.get(&f.path) {
                    f.fingerprint.clone_from(fp);
                }
            }
            next.catalogue = Some(catalogue);
            next.identities = Some(ids);
        }
        next
    }

    pub(crate) fn install(self) -> InstalledScan {
        self.install_on(
            &mut SCAN
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn install_on(self, current: &mut Arc<DependencyScan>) -> InstalledScan {
        let mut catalogue_version = current.version;
        if self.expected_version.is_none_or(|v| v == current.version) {
            let catalogue = self.catalogue.filter(|files| *files != current.catalogue);
            let ids = self.identities.filter(|files| *files != current.identities);
            // Preserve the original version sequence: each changed list costs one tick.
            if catalogue.is_some() || ids.is_some() {
                let next = Arc::make_mut(current);
                if let Some(files) = catalogue {
                    next.catalogue = files;
                    next.version += 1;
                }
                catalogue_version = next.version;
                if let Some(files) = ids {
                    next.identities = files;
                    next.version += 1;
                }
            }
        }
        InstalledScan {
            catalogue_version,
            view: Arc::clone(current),
        }
    }
}

// Keep the existing Rust callers that explicitly replace only one half. Complete scans above
// never publish through these two independent operations.
pub fn install_dependency_manifest(
    entries: impl IntoIterator<Item = (String, u32, PathBuf)>,
) -> u64 {
    install_dependency_manifest_with_fingerprints(entries, None)
}
pub fn install_dependency_manifest_with_fingerprints(
    entries: impl IntoIterator<Item = (String, u32, PathBuf)>,
    fp: Option<&HashMap<PathBuf, String>>,
) -> u64 {
    DependencyScanUpdate {
        catalogue: Some(selected(entries, fp)),
        identities: None,
        expected_version: None,
    }
    .install()
    .view
    .version
}
pub fn install_dependency_identity_manifest(
    entries: impl IntoIterator<Item = (String, u32, String, PathBuf)>,
) -> u64 {
    install_dependency_identity_manifest_with_fingerprints(entries, None)
}
pub fn install_dependency_identity_manifest_with_fingerprints(
    entries: impl IntoIterator<Item = (String, u32, String, PathBuf)>,
    fp: Option<&HashMap<PathBuf, String>>,
) -> u64 {
    DependencyScanUpdate {
        catalogue: None,
        identities: Some(identities(entries, fp)),
        expected_version: None,
    }
    .install()
    .view
    .version
}
pub fn dependency_manifest_snapshot() -> Vec<CataDependencyFile> {
    dependency_scan_snapshot().catalogue.clone()
}
pub fn dependency_identity_manifest_snapshot() -> Vec<DependencyIdentityFile> {
    dependency_scan_snapshot().identities.clone()
}
pub(crate) fn dependency_manifest_fingerprints_snapshot() -> Fingerprints {
    dependency_scan_snapshot().fingerprints()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete(label: &str, include_design: bool) -> DependencyScanUpdate {
        let cat = PathBuf::from(format!("{label}/cat"));
        let design = PathBuf::from(format!("{label}/design"));
        let mut ids = vec![("P".into(), 101, "CATA".into(), cat.clone())];
        if include_design {
            ids.push(("P".into(), 8000, "DESI".into(), design.clone()));
        }
        let fp = HashMap::from([(cat.clone(), "x".into()), (design, "y".into())]);
        DependencyScanUpdate::scanned([("P".into(), 101, cat)], ids, &fp)
    }

    #[test]
    fn versions_count_changed_lists_and_pinned_views_survive_replacement() {
        let mut current = Arc::new(DependencyScan::default());
        let first = complete("a", false).install_on(&mut current);
        assert_eq!((first.catalogue_version, first.view.version), (1, 2));
        let same = complete("a", false).install_on(&mut current);
        assert_eq!((same.catalogue_version, same.view.version), (2, 2));
        let added = complete("a", true).install_on(&mut current);
        assert_eq!((added.catalogue_version, added.view.version), (2, 3));
        let empty = DependencyScanUpdate::scanned([], [], &HashMap::new()).install_on(&mut current);
        assert_eq!((empty.catalogue_version, empty.view.version), (4, 5));
        assert!(empty.view.catalogue.is_empty() && empty.view.identities.is_empty());
        assert_eq!(first.view.catalogue[0].path, PathBuf::from("a/cat"));
        assert_eq!(first.view.identities.len(), 1);
        assert_eq!(added.view.identities.len(), 2);
    }

    #[test]
    fn a_changed_file_refresh_updates_both_lists_but_cannot_resurrect_an_old_choice() {
        let mut current = Arc::new(DependencyScan::default());
        let a = complete("a", false).install_on(&mut current).view;
        let dirty = HashMap::from([(PathBuf::from("a/cat"), "change".into())]);
        let late = DependencyScanUpdate::refreshed(&a, dirty.clone());
        let updated = DependencyScanUpdate::refreshed(&a, dirty).install_on(&mut current);
        assert_eq!((updated.catalogue_version, updated.view.version), (3, 4));
        assert_eq!(updated.view.catalogue[0].fingerprint, "change");
        assert_eq!(updated.view.identities[0].fingerprint, "change");
        let b = complete("b", true).install_on(&mut current).view;
        let after = late.install_on(&mut current).view;
        assert_eq!(b.version, after.version);
        assert_eq!(after.catalogue[0].path, PathBuf::from("b/cat"));
        assert_eq!(after.identities[1].path, PathBuf::from("b/design"));
    }
}
