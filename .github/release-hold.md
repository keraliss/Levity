# Team Mode release hold

While this file exists on main, the release planner blocks push, scheduled
and manual publication, including critical labels. CI continues normally.

Remove this file in a final PR after verifying the series together.

- Refresh the workspace and chat UI across themes.
- Check Team Mode controls and provider reservations across projects and tasks.
- Measure context reuse and token usage against single-agent runs.
- Test task delegation, isolated edits, integration and recovery under quota limits.
- Review accumulated changes and confirm release readiness.

Removing the file restores the usual rules immediately. The merge itself
can trigger a release with all accumulated changes.
