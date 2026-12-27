/** The cut o. `waiting` fills its centre. */
export function Mark({ size = 18, waiting = false }: { size?: number; waiting?: boolean }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      {waiting ? (
        <>
          <path d="M18.28 4.22A10 10 0 0 1 8.4 21.33Z" />
          <path d="M5.72 19.78A10 10 0 0 1 15.6 2.67Z" />
        </>
      ) : (
        <>
          <path d="M18.28 4.22A10 10 0 0 1 8.4 21.33L10.7 17.35A5.5 5.5 0 0 0 15.98 8.2Z" />
          <path d="M5.72 19.78A10 10 0 0 1 15.6 2.67L13.3 6.65A5.5 5.5 0 0 0 8.02 15.8Z" />
        </>
      )}
    </svg>
  );
}
