import { useEffect, useState } from "react";
import { readLocalImageDataUrl } from "../../api/tauri";

const MAX_PORTRAIT_CACHE_ENTRIES = 64;
const SAFE_RASTER_DATA_URL_PATTERN =
  /^data:image\/(?:png|jpe?g|webp|gif|bmp|avif);base64,[A-Za-z0-9+/=]+$/i;

const portraitCache = new Map<string, string>();
const portraitRequests = new Map<string, Promise<string | undefined>>();

function normalizePortraitPath(path?: string): string | undefined {
  const trimmed = path?.trim();
  if (!trimmed) {
    return undefined;
  }
  return trimmed;
}

function isDataUri(value: string): boolean {
  return value.slice(0, 5).toLowerCase() === "data:";
}

function getSafeInlinePortrait(value: string): string | undefined {
  return SAFE_RASTER_DATA_URL_PATTERN.test(value) ? value : undefined;
}

function getCachedPortrait(key: string): string | undefined {
  const cached = portraitCache.get(key);
  if (cached !== undefined) {
    portraitCache.delete(key);
    portraitCache.set(key, cached);
  }
  return cached;
}

function setCachedPortrait(key: string, value: string): void {
  if (portraitCache.has(key)) {
    portraitCache.delete(key);
  } else if (portraitCache.size >= MAX_PORTRAIT_CACHE_ENTRIES) {
    const oldestKey = portraitCache.keys().next().value;
    if (oldestKey !== undefined) {
      portraitCache.delete(oldestKey);
    }
  }
  portraitCache.set(key, value);
}

export function useCharacterPortrait(path?: string): string | undefined {
  const normalizedPath = normalizePortraitPath(path);
  const [portraitSrc, setPortraitSrc] = useState<string | undefined>(() => {
    if (!normalizedPath) {
      return undefined;
    }
    if (isDataUri(normalizedPath)) {
      return getSafeInlinePortrait(normalizedPath);
    }
    return getCachedPortrait(normalizedPath);
  });

  useEffect(() => {
    if (!normalizedPath) {
      setPortraitSrc(undefined);
      return;
    }
    if (isDataUri(normalizedPath)) {
      setPortraitSrc(getSafeInlinePortrait(normalizedPath));
      return;
    }

    const cached = getCachedPortrait(normalizedPath);
    if (cached) {
      setPortraitSrc(cached);
      return;
    }

    let cancelled = false;
    const existing = portraitRequests.get(normalizedPath);
    const request =
      existing ??
      readLocalImageDataUrl(normalizedPath)
        .then((dataUrl) => {
          const safe = getSafeInlinePortrait(dataUrl);
          if (safe) {
            setCachedPortrait(normalizedPath, safe);
          }
          portraitRequests.delete(normalizedPath);
          return safe;
        })
        .catch(() => {
          portraitRequests.delete(normalizedPath);
          return undefined;
        });

    if (!existing) {
      portraitRequests.set(normalizedPath, request);
    }

    void request.then((value) => {
      if (!cancelled) {
        setPortraitSrc(value);
      }
    });

    return () => {
      cancelled = true;
    };
  }, [normalizedPath]);

  return portraitSrc;
}

export function clearCharacterPortraitCache(path?: string): void {
  const normalizedPath = normalizePortraitPath(path);
  if (!normalizedPath) {
    portraitCache.clear();
    portraitRequests.clear();
    return;
  }
  portraitCache.delete(normalizedPath);
  portraitRequests.delete(normalizedPath);
}
