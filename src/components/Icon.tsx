const icon_paths = {
  film: "M4 5h16v14H4zM8 5v14M16 5v14M4 9h4M4 15h4M16 9h4M16 15h4",
  user: "M12 12a4 4 0 100-8 4 4 0 000 8zM4 20c1-4 4-5 8-5s7 1 8 5",
  building: "M5 20V4h9v16M14 9h5v11M3 20h18M8 8h3M8 12h3M8 16h3",
  tag: "M4 4h8l8 8-8 8-8-8zM8 8h.01",
  folder: "M3 6h6l2 2h10v11H3z",
  inbox: "M4 13l2-8h12l2 8v6H4zM4 13h5l1 2h4l1-2h5",
  copy: "M8 8h12v12H8zM16 8V4H4v12h4",
  pulse: "M3 12h4l3-8 4 16 3-8h4",
  edit: "M4 20h4L19 9l-4-4L4 16zM13 7l4 4",
  alert: "M12 4l9 16H3zM12 10v4M12 17h.01",
  settings: "M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4",
  star: "M12 4l2.5 5 5.5.8-4 3.9.9 5.5-4.9-2.6-4.9 2.6.9-5.5-4-3.9 5.5-.8z",
  heart: "M12 20s-8-5-8-11a4.5 4.5 0 018-2.8A4.5 4.5 0 0120 9c0 6-8 11-8 11z",
  play: "M7 5l12 7-12 7z",
  theme: "M12 4a8 8 0 100 16zM12 4a8 8 0 010 16",
  search: "M11 18a7 7 0 100-14 7 7 0 000 14zM16 16l4 4",
  filter: "M4 6h16M7 12h10M10 18h4",
  down: "M12 5v14M6 13l6 6 6-6",
  up: "M12 19V5M6 11l6-6 6 6",
  chevron: "M6 9l6 6 6-6",
  refresh: "M20 11a8 8 0 10-2 6M20 5v6h-6",
  close: "M6 6l12 12M18 6L6 18",
  grid: "M4 4h7v7H4zM13 4h7v7h-7zM4 13h7v7H4zM13 13h7v7h-7z",
  list: "M4 6h16M4 12h16M4 18h16",
  wall: "M4 4h4v4H4zM10 4h4v4h-4zM16 4h4v4h-4zM4 10h4v4H4zM10 10h4v4h-4zM16 10h4v4h-4zM4 16h4v4H4zM10 16h4v4h-4zM16 16h4v4h-4z",
} as const;

export type IconName = keyof typeof icon_paths;

export default function Icon({
  name,
  className = "h-4 w-4",
}: {
  name: IconName;
  className?: string;
}) {
  return (
    <svg
      viewBox="0 0 24 24"
      className={`shrink-0 ${className}`}
      fill="none"
      stroke="currentColor"
      strokeWidth={1.75}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d={icon_paths[name]} />
    </svg>
  );
}
