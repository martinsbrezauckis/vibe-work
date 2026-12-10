/**
 * Small text helpers the features share: the last folder name of a path, a path's file name, and base64 of bytes.
 * Depends on: nothing. Called by: search results, the chat-copy location line, the explorer panel, the Allowed
 * list, image attachments, dictation, the file chooser and the file chips.
 * Invariants: `folderName` splits on both separators, ignores empty parts (doubled or trailing separators) and
 * returns the path itself when nothing is left (a root, or an empty path); `null` reads as "". `splitFileName` and
 * `fileName` cut after the last `/` or `\`, so a Windows path (`C:\work\a.ts`, `src\a.ts`, a `\\host\share` path) gives
 * its file name and a posix path is unchanged. `toBase64` encodes in chunks, because `String.fromCharCode` takes a
 * limited number of arguments.
 */

/** The last folder name of a path (`/work/shop` -> `shop`, `C:\work\shop` -> `shop`, `/` -> `/`). */
export function folderName(path: string | null): string {
  if (path === null) return "";
  return (
    path
      .split(/[\\/]+/)
      .filter((part) => part !== "")
      .at(-1) ?? path
  );
}

/** A path cut after its last separator (`/` or `\`): the folder part with its separator, and the file name. */
export function splitFileName(path: string): { folder: string; name: string } {
  const cut = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1;
  return { folder: path.slice(0, cut), name: path.slice(cut) };
}

/** The file name of a path in either spelling (`C:\work\a.ts` -> `a.ts`, `src/a.ts` -> `a.ts`). */
export function fileName(path: string): string {
  return splitFileName(path).name;
}

/** Base64 of `bytes`. */
export function toBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}
