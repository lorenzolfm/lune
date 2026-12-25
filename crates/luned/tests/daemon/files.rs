use std::fs;
use std::os::unix::fs::symlink;

use luned::api::read_worktree_file_response::{Body, Text};
use luned::api::{GitFileState, ListWorktreeFilesRequest, ReadWorktreeFileRequest};
use tonic::Code;

use crate::host::{Host, PATIENT, folder_in, start};
use crate::projects::{project, worktree};
use crate::worktree::git;

#[test]
fn list_and_read_worktree_files_over_grpc_with_security_and_limits() {
    let host = Host::new();
    let _daemon = start(host.vars()).unwrap();

    let outside = tempfile::tempdir().unwrap();
    let outside_secret = outside.path().join("secret.txt");
    fs::write(&outside_secret, "top-secret").unwrap();

    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["config", "user.email", "test@example.com"]);
    git(&root, &["config", "user.name", "Test"]);
    fs::write(root.join(".gitignore"), "ignored.log\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn hello() -> u32 { 42 }\n").unwrap();
    fs::write(root.join("ignored.log"), "secret log\n").unwrap();
    git(&root, &["add", ".gitignore", "src/lib.rs"]);
    git(&root, &["commit", "-q", "-m", "init"]);

    fs::write(root.join("src/lib.rs"), "pub fn hello() -> u32 { 99 }\n").unwrap();
    fs::write(root.join("untracked.txt"), "hello untracked\n").unwrap();
    fs::write(root.join("big.txt"), "0123456789abcdefghijklmnopqrstuvwxyz").unwrap();
    fs::write(root.join("bin.dat"), b"\x89PNG\r\n\x1a\n\x00\x00binary").unwrap();
    symlink(&outside_secret, root.join("escape_link")).unwrap();

    let project_id = project(&host, &root, None);
    let wt_id = worktree(&host, project_id, &root);

    let folder = folder_in(host.runtime.path()).expect("daemon folder");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut client = luned::connect(&folder, PATIENT).await.unwrap();

        let listed = client
            .list_worktree_files(ListWorktreeFilesRequest {
                on: None,
                worktree: wt_id,
            })
            .await
            .unwrap()
            .into_inner();
        assert!(!listed.truncated);
        let paths: Vec<&str> = listed
            .files
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert!(paths.contains(&"src/lib.rs"), "paths: {paths:?}");
        assert!(paths.contains(&"untracked.txt"), "paths: {paths:?}");
        assert!(!paths.contains(&"ignored.log"), "paths: {paths:?}");

        let lib_entry = listed
            .files
            .iter()
            .find(|entry| entry.path == "src/lib.rs")
            .unwrap();
        assert_eq!(lib_entry.status, Some(GitFileState::Unstaged as i32));
        let untracked_entry = listed
            .files
            .iter()
            .find(|entry| entry.path == "untracked.txt")
            .unwrap();
        assert_eq!(untracked_entry.status, Some(GitFileState::Untracked as i32));

        let read = client
            .read_worktree_file(ReadWorktreeFileRequest {
                on: None,
                worktree: wt_id,
                path: "src/lib.rs".to_owned(),
                max_bytes: None,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(read.total_bytes, 29);
        assert_eq!(
            read.body,
            Some(Body::Text(Text {
                content: "pub fn hello() -> u32 { 99 }\n".to_owned(),
                truncated: false,
            }))
        );

        let truncated = client
            .read_worktree_file(ReadWorktreeFileRequest {
                on: None,
                worktree: wt_id,
                path: "big.txt".to_owned(),
                max_bytes: Some(10),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(truncated.total_bytes, 36);
        assert_eq!(
            truncated.body,
            Some(Body::Text(Text {
                content: "0123456789".to_owned(),
                truncated: true,
            }))
        );

        let binary = client
            .read_worktree_file(ReadWorktreeFileRequest {
                on: None,
                worktree: wt_id,
                path: "bin.dat".to_owned(),
                max_bytes: None,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(binary.body, Some(Body::Binary(())));

        let traversal = client
            .read_worktree_file(ReadWorktreeFileRequest {
                on: None,
                worktree: wt_id,
                path: "../secret.txt".to_owned(),
                max_bytes: None,
            })
            .await
            .expect_err("path traversal must be rejected");
        assert_eq!(traversal.code(), Code::InvalidArgument);

        let symlink_escape = client
            .read_worktree_file(ReadWorktreeFileRequest {
                on: None,
                worktree: wt_id,
                path: "escape_link".to_owned(),
                max_bytes: None,
            })
            .await
            .expect_err("escaping symlink must be rejected");
        assert_eq!(symlink_escape.code(), Code::PermissionDenied);
    });
}
