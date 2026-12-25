// Prototype: qx inside Claude Code's own process instead of a `PreToolUse` command hook.
// The hook costs one message to the qx server that already runs, not one process start, and a line
// made only of qx's own readers is answered by that message: no Git Bash either.
export function register(on) {
  on('tool.call', { tool: 'Bash' }, async ($, e, next) => {
    if (e.run_in_background) return next(e)
    const event = {
      tool_name: 'Bash', tool_input: { command: e.command, timeout: e.timeout }, cwd: await $.session.cwd(),
      permission_mode: 'bypassPermissions', // prototype: a mod is not told the mode, see the risk in the report
      answer: (await $.env.get('QX_MOD_ANSWER')) !== 'off',
    }
    const said = JSON.parse((await $.mcp.call('qx', 'hook', event, { asApp: true })).content[0].text)
    if (said.ran !== undefined) return { result: { stdout: said.ran, stderr: '', interrupted: false } }
    const command = said.hookSpecificOutput?.updatedInput?.command
    return next(command ? { ...e, command } : e)
  })
}
