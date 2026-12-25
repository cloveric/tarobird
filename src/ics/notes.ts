/** A description can contain HTML. Show what it says. */
export function plainNotes(description: string): string {
  if (!/<[a-z/!][^>]*>|&(?:[a-z]+|#\d+);/i.test(description)) return description;
  return description.replace(/<br\s*\/?>|<\/(?:p|div|li|h[1-6]|tr)>/gi, "\n").replace(/<[a-z/!][^>]*>/gi, "")
    .replace(/&nbsp;/gi, " ").replace(/&lt;/gi, "<").replace(/&gt;/gi, ">").replace(/&quot;/gi, "\"").replace(/&#39;|&apos;/gi, "'").replace(/&amp;/gi, "&")
    .replace(/\n{3,}/g, "\n\n").trim();
}
