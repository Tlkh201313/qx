use super::*;

#[test]
fn qx_does_not_hand_its_own_stdio_to_children() {
    // A daemon started by a command would otherwise hold qx's stdout (an MCP pipe) open forever.
    seal_std_handles();
    for (name, inheritable) in std_handles::inheritable() {
        assert!(!inheritable, "{name} is still inheritable");
    }
}
