/** Immutable keyed updates used by the Git controller; independent of core calls and UI rendering. */
export function put<T>(map: Readonly<Record<string, T>>, key: string, value: T): Record<string, T> {
  return { ...map, [key]: value };
}
