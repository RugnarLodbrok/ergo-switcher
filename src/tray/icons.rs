use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const DIRECTORY: &str = "true-switcher/icons";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Icon {
    Light,
    Dark,
    Error,
}

const EMBEDDED: [(Icon, &[u8]); 3] = [
    (Icon::Light, include_bytes!("icons/e_light.svg")),
    (Icon::Dark, include_bytes!("icons/e_dark.svg")),
    (Icon::Error, include_bytes!("icons/e_red.svg")),
];

impl Icon {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Light => "e_light",
            Self::Dark => "e_dark",
            Self::Error => "e_red",
        }
    }

    pub(super) fn file(self, directory: &Path) -> PathBuf {
        directory.join(self.name()).with_extension("svg")
    }
}

#[derive(Default)]
pub(super) struct IconCache(Option<PathBuf>);

impl IconCache {
    pub(super) fn prepare() -> Self {
        match crate::xdg::get().cache.as_deref() {
            Some(base) => Self::in_directory(base),
            None => {
                log::warn!(
                    "true-switcher: cannot find the icon cache: XDG_CACHE_HOME and HOME have no absolute path"
                );
                Self::default()
            }
        }
    }

    pub(super) fn in_directory(base: &Path) -> Self {
        let directory = base.join(DIRECTORY);
        match fs::create_dir_all(&directory) {
            Ok(()) => {
                for (icon, bytes) in EMBEDDED {
                    let path = icon.file(&directory);
                    if let Err(error) = refresh(&directory, &path, bytes) {
                        log::warn!("true-switcher: cannot cache {}: {error}", path.display());
                    }
                }
            }
            Err(error) => {
                log::warn!(
                    "true-switcher: cannot create {}: {error}",
                    directory.display()
                );
            }
        }
        Self(Some(directory))
    }

    pub(super) fn theme_path(&self) -> &str {
        self.0.as_deref().and_then(Path::to_str).unwrap_or_default()
    }

    pub(super) fn notification_path(&self, icon: Icon) -> String {
        self.0
            .as_deref()
            .map(|directory| icon.file(directory))
            .filter(|file| file.is_file() && fs::File::open(file).is_ok())
            .and_then(|file| file.into_os_string().into_string().ok())
            .unwrap_or_default()
    }
}

fn refresh(directory: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    if path.is_file() && fs::read(path).is_ok_and(|cached| cached == bytes) {
        return Ok(());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;

    #[test]
    fn creates_all_embedded_icons_and_replaces_only_the_changed_file() {
        let base = tempfile::tempdir().unwrap();
        let cache = IconCache::in_directory(base.path());
        let directory = Path::new(cache.theme_path());
        for (icon, bytes) in EMBEDDED {
            assert_eq!(fs::read(icon.file(directory)).unwrap(), bytes);
        }
        let changed = Icon::Light.file(directory);
        let untouched = Icon::Dark.file(directory);
        fs::write(&changed, "old icon").unwrap();
        let old_changed = fs::metadata(&changed).unwrap().ino();
        let old_untouched = fs::metadata(&untouched).unwrap().ino();

        IconCache::in_directory(base.path());

        assert_eq!(fs::read(&changed).unwrap(), EMBEDDED[0].1);
        assert_ne!(fs::metadata(changed).unwrap().ino(), old_changed);
        assert_eq!(fs::metadata(untouched).unwrap().ino(), old_untouched);
    }

    #[test]
    fn an_unavailable_cache_has_no_notification_icon() {
        let base = tempfile::NamedTempFile::new().unwrap();
        let cache = IconCache::in_directory(base.path());
        assert!(cache.notification_path(Icon::Error).is_empty());
    }
}
