import "./busy-mark.css";

/** Something is running: two see-through sweets, pink and yellow, pass through
 * each other. Takes the room of an icon of the same size. The text beside it,
 * or the label of its button, says what is running. */
export function BusyMark({ size = 24, className }: { size?: number; className?: string }) {
  return <svg className={className ? `busy-mark ${className}` : "busy-mark"} width={size} height={size} viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="6.4"/><circle cx="12" cy="12" r="6.4"/></svg>;
}
