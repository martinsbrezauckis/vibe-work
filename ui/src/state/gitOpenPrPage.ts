/** Opens a newly created PR in the system browser and returns a readable failure for the Git bar.
 * Depends on: core client, Git URL validation. Called by: the PR creation flow. */
import { httpsLink } from "../features/git/model";
import { toCallError, type CoreClient } from "../protocol/client/types";

/** Only validated HTTPS forge addresses are handed to the native browser opener. */
export async function openPrPage(client: CoreClient, url: string | null): Promise<string | null> {
  const page = httpsLink(url);
  if (page === null) return null;
  try {
    await client.openLink(page.url);
    return null;
  } catch (thrown) {
    return toCallError(thrown).error.message;
  }
}
