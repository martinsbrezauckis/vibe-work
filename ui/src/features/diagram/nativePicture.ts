/**
 * The native calls the Diagram tab makes for a picture, following the core command contracts:
 * the core command `copyPicture {png}` answering `done`, the app's save dialog call
 * `savePicture(png): Promise<string | null>` (the written path, or null when the person cancels), and, for the Debug
 * API only, the core command `savePicture {png, destination}` answering `pictureSaved {path}`. `png` is base64
 * without a `data:` prefix. The page never names a file path itself.
 * Depends on: AppContext (core). Called by: DiagramTab, diagramRoute.
 */
import type { App } from "../shell/AppContext";

/** What the tab and the route use. */
export interface PictureNative {
  /** Puts the PNG on the clipboard; rejects when the core refuses or the write fails. */
  copyPicture(png: string): Promise<void>;
  /** The system's save dialog; the path written, or null when the person cancelled. */
  savePicture(png: string): Promise<string | null>;
  /** Debug API only: writes the PNG to `destination` (the core allows it only to that origin). */
  savePictureTo(png: string, destination: string): Promise<string>;
}

/** The native side of this app, or null when it has no save dialog call (the picture buttons are then left out). */
export function pictureNative(app: App): PictureNative | null {
  const core = app.core;
  if (core === null) return null;
  const client = core.client;
  if (typeof client.savePicture !== "function") return null;
  return {
    async copyPicture(png) {
      const result = await core.run({ type: "copyPicture", png });
      if (result.type !== "done") throw new Error("The clipboard write did not complete.");
    },
    savePicture: (png) => client.savePicture(png),
    async savePictureTo(png, destination) {
      const result = await core.run({ type: "savePicture", png, destination });
      if (result.type !== "pictureSaved") throw new Error("The picture was not saved.");
      return result.path;
    },
  };
}
