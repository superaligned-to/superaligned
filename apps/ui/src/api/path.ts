export type Params = Record<string, string | number | undefined>;

export function path(route: string, params: Params): string {
  const query = new URLSearchParams();

  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== "") {
      query.set(key, String(value));
    }
  }

  const text = query.toString();

  return text === "" ? route : `${route}?${text}`;
}
