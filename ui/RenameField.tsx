/** The name of a chat while the user types a new one: Enter keeps it, Escape does not. */
export function RenameField({
  name,
  onDone,
}: {
  name: string;
  /** Undefined: nothing changed. */
  onDone: (name?: string) => void;
}) {
  return (
    <input
      className="rename-field"
      aria-label="Chat name"
      defaultValue={name}
      maxLength={60}
      autoFocus
      onFocus={(e) => e.target.select()}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.nativeEvent.isComposing) return;
        if (e.key === "Escape") e.currentTarget.value = name;
        if (e.key === "Enter" || e.key === "Escape") e.currentTarget.blur();
      }}
      onBlur={(e) => {
        const next = e.target.value.trim().replace(/\s+/g, " ");
        onDone(next && next !== name ? next : undefined);
      }}
    />
  );
}
