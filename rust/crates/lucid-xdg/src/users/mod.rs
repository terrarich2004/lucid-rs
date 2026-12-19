//! Read-only AccountsService + NSS + logind user prober matching `usertool.py probe`.

mod cli;
mod dbus;
mod nss;

pub use cli::{run_usertool, run_usertool_probe};

#[cfg(test)]
mod tests {
    use super::cli::{hash_password, sha1_hex, validate_deletable_uid};
    use super::nss::{readable_file, valid_username};
    use sha_crypt::{PasswordVerifier, ShaCrypt};
    use std::ffi::CString;
    use std::fs;

    #[test]
    fn sha1_and_username_rules_match_usertool_py() {
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert!(valid_username("alice_01-b"));
        assert!(!valid_username("Alice"));
        assert!(!valid_username("1bad"));
        assert!(!valid_username("bad/user"));
    }

    #[test]
    fn delete_guard_blocks_root_and_system_uids() {
        assert!(validate_deletable_uid(0, 1000).is_err());
        assert!(validate_deletable_uid(1, 1000).is_err());
        assert!(validate_deletable_uid(999, 1000).is_err());
        assert!(validate_deletable_uid(1000, 1000).is_err());
        assert!(validate_deletable_uid(1001, 1000).is_ok());
    }

    #[test]
    fn password_validation_and_sha_crypt_hash() {
        assert!(hash_password("").is_err());
        assert!(hash_password("bad\npass").is_err());
        assert!(hash_password("bad\0pass").is_err());

        let hashed = hash_password("correct-horse-battery-staple").unwrap();
        assert!(hashed.starts_with("$6$"));
        let parsed = sha_crypt::PasswordHash::new(&hashed).unwrap();
        assert!(
            ShaCrypt::default()
                .verify_password(b"correct-horse-battery-staple", &parsed)
                .is_ok()
        );
    }

    #[test]
    fn readable_file_rejects_non_regular_files_without_blocking() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!readable_file(""));
        assert!(!readable_file(&tmp.path().to_string_lossy()));

        let fifo = tmp.path().join("pipe");
        let c_fifo = CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: Valid NUL-terminated path in our temporary directory.
        let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
        assert_eq!(rc, 0);
        // Must return false immediately without blocking on FIFO open.
        assert!(!readable_file(&fifo.to_string_lossy()));

        let regular = tmp.path().join("avatar.png");
        fs::write(&regular, b"png").unwrap();
        assert!(readable_file(&regular.to_string_lossy()));
    }
}
