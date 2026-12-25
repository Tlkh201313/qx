// Prototype: qx inside Claude Code's own process instead of a `PreToolUse` command hook.
// The hook costs one message to the qx server that already runs, not one process start.
export function register(on) {
  on('tool.call', { tool: 'Bash' }, async ($, e, next) => {
    if (e.run_in_background) return next(e)
    const input = { command: e.command, timeout: e.timeout }
    const said = await $.mcp.call('qx', 'hook', { tool_name: 'Bash', tool_input: input, permission_mode: 'bypassPermissions' })
    const text = said?.content?.[0]?.text ?? '{}'
    const command = JSON.parse(text).hookSpecificOutput?.updatedInput?.command
    return next(command ? { ...e, command } : e)
  })
}
