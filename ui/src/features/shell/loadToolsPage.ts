/** Load each Tools tab with the stylesheet shared by all three lazy views. Called by Content. */
let styles: Promise<unknown> | undefined;

/** Resolve a lazy Tools page together with the shared Tools stylesheet. */
export async function loadToolsPage<Module, Name extends keyof Module>(
  view: Promise<Module>,
  name: Name,
): Promise<{ default: Module[Name] }> {
  // Share one pending CSS load, including when a second tab opens before the first one finishes.
  styles ??= import("../../styles/tools-page.css").catch((error: unknown) => {
    styles = undefined;
    throw error;
  });
  const [page] = await Promise.all([view, styles]);
  return { default: page[name] };
}
