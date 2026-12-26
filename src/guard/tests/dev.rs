use super::*;

#[test]
fn force_push_and_destructive_git() {
    let cwd = Path::new(r"C:\work\proj");
    assert!(!check_mode(Mode::Safe, "git", &c(&["push", "--force", "origin", "main"]), Some(cwd)).allowed());
    assert_eq!(check_mode(Mode::Safe, "git", &c(&["push", "origin", "main"]), Some(cwd)).level, Level::Allow);
    assert_eq!(check_mode(Mode::Safe, "git", &c(&["reset", "--hard"]), Some(cwd)).level, Level::Warn);
    assert!(!check_mode(Mode::Strict, "git", &c(&["reset", "--hard"]), Some(cwd)).allowed());
}

#[test]
fn mirror_pushes_and_refspec_deletes_are_judged() {
    assert!(denied("git push --mirror origin"));
    assert_eq!(level("git push origin :main"), Level::Warn);
    assert_eq!(level("git push -d origin old"), Level::Warn);
    assert_eq!(level("git push origin main"), Level::Allow);
}

#[test]
fn global_valued_flags_do_not_hide_git_or_kubectl_subcommands() {
    for bad in [
        "git --config-env core.editor=ED push --force origin main",
        "git --super-prefix sub/ push --force origin main",
    ] {
        assert!(denied(bad), "expected deny: {bad}");
    }
    for warn in [
        "git --config-env core.editor=ED reset --hard",
        "git --super-prefix sub/ clean -fd",
        "kubectl delete pod api",
        "kubectl -n prod delete pod api",
        "kubectl --kubeconfig prod.yaml delete pod api",
        "kubectl -s https://k8s.example delete ns prod",
        "kubectl --server https://k8s.example --cluster prod --user admin delete deploy web",
        "kubectl --as system:admin --as-group wheel --token tok delete svc db",
        "kubectl --cache-dir /tmp/kc --certificate-authority ca.crt delete job x",
    ] {
        assert_eq!(level(warn), Level::Warn, "expected warn: {warn}");
    }
    for ok in [
        "git --config-env core.editor=ED status",
        "git --config-env core.editor=ED push --dry-run --force origin main",
        "kubectl --kubeconfig prod.yaml get pods",
        "kubectl -s https://k8s.example get ns",
    ] {
        assert_eq!(level(ok), Level::Allow, "expected allow: {ok}");
    }
}

#[test]
fn deleting_git_history_warns() {
    assert_eq!(level("rm -rf .git"), Level::Warn);
    assert_eq!(level("rm -rf ./.git/"), Level::Warn);
    assert_eq!(level("rm -rf .github"), Level::Allow);
}

#[test]
fn git_dry_runs_only_report() {
    for c in ["git push --force --dry-run", "git push -fn origin main", "git push --mirror -n", "git clean -fdn", "git clean -f --dry-run", "git reflog expire -n --expire=now --all"] {
        assert_eq!(level(c), Level::Allow, "{c}");
    }
    for c in ["git push --force --dry-run --no-dry-run", "git push --force -o -n", "git push --force --push-option -n"] {
        assert!(denied(c), "{c}");
    }
    for c in ["git clean -fd -- -n", "git clean -fd -e -n", "git clean -fdenode", "git commit -n -m x && git clean -f"] {
        assert_eq!(level(c), Level::Warn, "{c}");
    }
}

#[test]
fn bucket_delete_is_the_s3_operation() {
    all_warned("deletes an S3 bucket", &["aws s3 rb s3://bucket --force", "aws --profile dev s3 rb s3://bucket --force"]);
    all_allowed(&["aws s3 cp ./notes s3 rb --force", "aws s3 ls --recursive", "aws s3 rb s3://bucket"]);
    all_warned("recursively deletes", &["aws s3 rm s3://bucket/file --recursive"]);
}

#[test]
fn recursive_delete_is_the_s3_operation() {
    all_warned("recursively deletes", &[
        "aws s3 rm s3://bucket/file --recursive",
        "aws --profile dev s3 rm s3://bucket/file --recursive",
    ]);
    all_allowed(&["aws s3 cp ./notes s3 rm --recursive", "aws s3 ls --recursive", "aws s3 rm s3://bucket/file"]);
}

#[test]
fn removal_words_are_adjacent_subcommands() {
    all_warned("removes containers", &[
        "docker volume rm data",
        "docker volume prune -f",
        "docker system prune",
        "docker rmi app:latest",
    ]);
    all_allowed(&[
        "docker run --name myvolume rm",
        "docker run --name myvolume busybox",
        "docker volume ls",
        "docker images",
    ]);
}
