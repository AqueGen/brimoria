export function Mark({ size = 22, label }: { size?: number; label?: string }) {
  return (
    <svg
      viewBox="0 0 32 32"
      width={size}
      height={size}
      fill="currentColor"
      {...(label ? { role: "img", "aria-label": label } : { "aria-hidden": true })}
    >
      <path d="M2 2H30V6H2Z M2 10H6V26H10V10H14V30H2Z M18 10H22V26H26V10H30V30H18Z" />
    </svg>
  );
}
