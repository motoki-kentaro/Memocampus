//! The Chrome profile a request comes from (Issue #105, Slice 1).
//!
//! The extension makes a random UUID once per Chrome profile and keeps it in that profile's
//! `chrome.storage.local`; every request it sends carries it (`profileScope`). The host keeps the
//! state that belongs to one profile (its active vault, its config lock, the work state of vault
//! operations, its start of recording) in `<app dir>\profiles\<scope>\`. What all profiles of the
//! Windows user share (the policy, the key store, the MCP token) stays in the app directory.
//!
//! A scope is a routing identifier, not a credential: any process of the same Windows user can
//! send any scope, as it can read the files themselves. It keeps the profiles of one person apart
//! in normal use; it is no security boundary between them.
//!
//! Only the canonical form is accepted (a version 4 UUID, lower case, hyphenated), so a scope is a
//! single directory name and can never name another path.

use std::path::{Path, PathBuf};

/// The directory under the app directory that holds one directory per profile scope.
pub const PROFILES_DIR: &str = "profiles";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProfileScope(String);

impl ProfileScope {
    /// The scope written exactly as the extension makes it, or None.
    pub fn parse(text: &str) -> Option<Self> {
        let id = uuid::Uuid::parse_str(text).ok()?;
        let canonical = id.hyphenated().to_string();
        (id.get_version_num() == 4
            && id.get_variant() == uuid::Variant::RFC4122
            && canonical == text)
            .then_some(Self(canonical))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `<app_dir>\profiles\<scope>`.
    pub fn dir_in(&self, app_dir: &Path) -> PathBuf {
        app_dir.join(PROFILES_DIR).join(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_canonical_v4_form_is_a_scope() {
        let good = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
        assert_eq!(ProfileScope::parse(good).unwrap().as_str(), good);
        for bad in [
            "",
            "3F2504E0-4F89-41D3-9A0C-0305E82C3301", // upper case
            "3f2504e04f8941d39a0c0305e82c3301",     // no hyphens
            "{3f2504e0-4f89-41d3-9a0c-0305e82c3301}",
            "urn:uuid:3f2504e0-4f89-41d3-9a0c-0305e82c3301",
            " 3f2504e0-4f89-41d3-9a0c-0305e82c3301",
            "3f2504e0-4f89-11d3-9a0c-0305e82c3301", // version 1
            "3f2504e0-4f89-41d3-ca0c-0305e82c3301", // not the RFC 4122 variant
            "00000000-0000-0000-0000-000000000000",
            "..",
            "../profiles/3f2504e0-4f89-41d3-9a0c-0305e82c3301",
            "3f2504e0-4f89-41d3-9a0c-0305e82c3301/..",
            "3f2504e0-4f89-41d3-9a0c-0305e82c3301\\x",
            "C:\\Users",
        ] {
            assert_eq!(ProfileScope::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_scope_names_one_directory_under_profiles() {
        let scope = ProfileScope::parse("3f2504e0-4f89-41d3-9a0c-0305e82c3301").unwrap();
        let app = Path::new("app");
        let dir = scope.dir_in(app);
        assert_eq!(dir.parent().unwrap(), app.join(PROFILES_DIR));
        assert_eq!(dir.file_name().unwrap(), scope.as_str());
    }
}
