use super::fs_guard::{
    checked_review_target, remove_review_file, restore_review_file, review_keep_reject_plan,
    strip_verbatim_prefix, ReviewFsOp,
};
use super::*;

    fn sample_files() -> Vec<EditedFile> {
        vec![
            EditedFile::new(
                "/ws/mod.rs".into(),
                "mod.rs".into(),
                Some("old\n".into()),
                "new\n".into(),
            ),
            EditedFile::new("/ws/new.rs".into(), "new.rs".into(), None, "fresh\n".into()),
            EditedFile::deleted("/ws/gone.rs".into(), "gone.rs".into(), "gone body\n".into()),
            EditedFile::moved(
                "/ws/from.rs".into(),
                "from.rs".into(),
                "from body\n".into(),
                "/ws/to.rs".into(),
                "to.rs".into(),
                None,
                "from body\n".into(),
            ),
            EditedFile::moved(
                "/ws/from2.rs".into(),
                "from2.rs".into(),
                "from2 body\n".into(),
                "/ws/to2.rs".into(),
                "to2.rs".into(),
                Some("dest old\n".into()),
                "from2 body\n".into(),
            ),
        ]
    }

    #[test]
    fn keep_plan_includes_text_and_moved_targets_but_skips_deleted() {
        let files = sample_files();
        let plan = review_keep_reject_plan(&files, true);
        assert_eq!(
            plan.keep_paths,
            vec![
                "/ws/mod.rs".to_owned(),
                "/ws/new.rs".to_owned(),
                "/ws/to.rs".to_owned(),
                "/ws/to2.rs".to_owned()
            ]
        );
        assert!(plan.reject_paths.is_empty());
        assert!(plan.fs_ops.is_empty());
    }

    #[test]
    fn undo_plan_restores_deleted_and_moved_and_rejects_text_files() {
        let files = sample_files();
        let plan = review_keep_reject_plan(&files, false);
        assert_eq!(plan.reject_paths, vec!["/ws/mod.rs", "/ws/new.rs"]);
        assert_eq!(
            plan.fs_ops,
            vec![
                ReviewFsOp::Restore {
                    abs: "/ws/gone.rs".into(),
                    text: "gone body\n".into()
                },
                ReviewFsOp::Restore {
                    abs: "/ws/from.rs".into(),
                    text: "from body\n".into()
                },
                ReviewFsOp::Remove {
                    abs: "/ws/to.rs".into(),
                    expected: Some("from body\n".into())
                },
                ReviewFsOp::Restore {
                    abs: "/ws/from2.rs".into(),
                    text: "from2 body\n".into()
                },
                ReviewFsOp::Restore {
                    abs: "/ws/to2.rs".into(),
                    text: "dest old\n".into()
                },
            ]
        );
        assert_eq!(
            plan.keep_paths,
            vec!["/ws/gone.rs", "/ws/from.rs", "/ws/from2.rs", "/ws/to2.rs"]
        );
    }

    #[test]
    fn safe_path_guard_and_fs_restore() {
        let root = std::env::temp_dir().join(format!(
            "winc_complete_review_guard_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let root_canon = root.canonicalize().unwrap();
        let abs = |rel: &str| {
            format!(
                "{}/{}",
                root_canon.to_string_lossy().replace('\\', "/"),
                rel
            )
        };

        // Restore creates missing parent dirs and writes content.
        let nested = abs("sub/deep/a.txt");
        restore_review_file(&root, &nested, "hello world\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("sub/deep/a.txt")).unwrap(),
            "hello world\n"
        );

        // Guard rejects relative paths, outside-workspace paths, and .git paths.
        assert!(restore_review_file(&root, "relative/a.txt", "x").is_err());
        let outside = std::env::temp_dir().join(format!(
            "winc_complete_review_outside_{}.txt",
            std::process::id()
        ));
        let outside_abs = outside.to_string_lossy().replace('\\', "/");
        assert!(checked_review_target(&root, &strip_verbatim_prefix(&outside_abs)).is_err());
        let git_path = abs(".git/config");
        let err = checked_review_target(&root, &git_path).unwrap_err();
        assert!(err.contains(".git"), "{err}");

        // Never delete directories; never remove a file whose content changed.
        std::fs::create_dir_all(root.join("sub/dir1")).unwrap();
        let dir_abs = abs("sub/dir1");
        let err = remove_review_file(&root, &dir_abs, None).unwrap_err();
        assert!(err.contains("refusing to remove"), "{err}");
        let target = abs("sub/b.txt");
        std::fs::write(root.join("sub/b.txt"), "changed\n").unwrap();
        let err = remove_review_file(&root, &target, Some("expected\n")).unwrap_err();
        assert!(err.contains("content changed"), "{err}");
        remove_review_file(&root, &target, Some("changed\n")).unwrap();
        assert!(!root.join("sub/b.txt").exists());
        // Removing a missing file is idempotent.
        remove_review_file(&root, &target, Some("changed\n")).unwrap();

        // Overwriting a directory is rejected.
        let err = restore_review_file(&root, &dir_abs, "x").unwrap_err();
        assert!(err.contains("directory"), "{err}");

        #[cfg(unix)]
        {
            let link = root.join("sub/link.txt");
            std::os::unix::fs::symlink(root.join("sub/deep/a.txt"), &link).unwrap();
            let link_abs = abs("sub/link.txt");
            let err = checked_review_target(&root, &link_abs).unwrap_err();
            assert!(err.contains("symlink"), "{err}");
        }
        #[cfg(windows)]
        {
            let link = root.join("sub/link.txt");
            if std::os::windows::fs::symlink_file(root.join("sub/deep/a.txt"), &link).is_ok() {
                let link_abs = abs("sub/link.txt");
                assert!(checked_review_target(&root, &link_abs).is_err());
            }
        }

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&outside);
    }
