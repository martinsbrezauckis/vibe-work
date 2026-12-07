/**
 * The app's own version, fixed when the UI is built (`ui/package.json`, which a release sets to the app version).
 * Shown where the person must not wait for the core's first status answer (Settings › About). The core's status
 * stays the source for what only the core knows (the Vibe server, runtime details).
 * Depends on: ui/package.json. Called by: features/settings/AboutSettings.
 */
import { version } from "../../package.json";

/** The version this UI was built as, for example "0.1.24". */
export const BUILD_APP_VERSION: string = version;
