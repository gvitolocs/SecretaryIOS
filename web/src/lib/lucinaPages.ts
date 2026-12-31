/**
 * Where Lucina is on the page: her chat (`/`) and the chats (`/chats`), at every width and inside Secretary Code.
 * Every other page has the whole window (owner, 2026-12-31: "remove the lucina tab and chat from every other tab").
 */
export function lucinaOnPage(pathname: string): boolean {
  return pathname === "/" || pathname === "/chats" || pathname.startsWith("/chats/");
}
