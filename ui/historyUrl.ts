/** The page with all commits, when the remote is on GitHub. */
export function historyUrl(remote: string | undefined) {
  const repo = remote?.match(
    /^(?:https:\/\/(?:[^@/]+@)?|ssh:\/\/git@|git@)github\.com[/:]([\w.-]+\/[\w.-]+?)(?:\.git)?\/?$/,
  )?.[1];
  return repo && `https://github.com/${repo}/commits`;
}
