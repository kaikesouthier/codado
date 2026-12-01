/**
 * The codado mark (Feito in the house colors, docs/identity/README.md): an indigo tile with a white
 * "c" and a paper stem that together read "d". Fixed brand colors in every theme. At 24 px and
 * below it draws the heavier small version. electron/icons.ts rasterizes the same geometry.
 */
export function BrandMark({ size = 22 }: { size?: number }) {
  const small = size <= 24;
  return (
    <svg width={size} height={size} viewBox="0 0 512 512" aria-hidden className="shrink-0">
      <rect width="512" height="512" rx="112" fill="#4F62CF" />
      {small ? (
        <>
          <path d="M283.9 228.1A96 96 0 1 0 283.9 363.9" fill="none" stroke="#FFFFFF" strokeWidth="84" />
          <rect x="346" y="78" width="84" height="356" fill="#F2E3BF" />
        </>
      ) : (
        <>
          <path d="M309.6 225.7A100 100 0 1 0 309.6 354.3" fill="none" stroke="#FFFFFF" strokeWidth="68" />
          <rect x="345" y="88" width="68" height="336" fill="#F2E3BF" />
        </>
      )}
    </svg>
  );
}
