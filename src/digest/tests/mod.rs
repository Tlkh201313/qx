use super::*;
use super::diagnostic::*;
use super::diff::*;
use super::git::*;
use super::json::*;
use super::label::*;
use super::paths::*;
use super::search::*;
use super::traceback::*;

mod diagnostic;
mod diff;
mod dispatch;
mod git;
mod json;
mod label;
mod paths;
mod search;
mod traceback;

fn assert_has(out: &str, wants: &[&str]) {
    for w in wants {
        assert!(out.contains(w), "{w}: {out}");
    }
}
