const ICON_CACHE_KEY = "hz-process-icons";
const ICON_CACHE_MAX = 100;

let snapshot: Record<string, string> | undefined;

export function loadIconCache() {
  return (snapshot ??= readIcons());
}

function readIcons(): Record<string, string> {
  try {
    const parsed: unknown = JSON.parse(
      localStorage.getItem(ICON_CACHE_KEY) ?? "{}",
    );
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    return Object.fromEntries(
      Object.entries(parsed).filter(
        (entry): entry is [string, string] => typeof entry[1] === "string",
      ),
    );
  } catch {
    return {};
  }
}

export function saveIconToCache(name: string, icon: string) {
  const cache = { ...loadIconCache(), [name]: icon };
  const keys = Object.keys(cache);
  if (keys.length > ICON_CACHE_MAX) {
    for (const stale of keys.slice(0, keys.length - ICON_CACHE_MAX)) {
      delete cache[stale];
    }
  }
  snapshot = cache;
  try {
    localStorage.setItem(ICON_CACHE_KEY, JSON.stringify(cache));
  } catch {
    // Cache writes are best-effort; private mode or quota limits can fail here.
  }
}
