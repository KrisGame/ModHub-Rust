import type { JobProgress } from "../ipc/jobs";

export function JobProgressBar({
  label,
  progress,
}: {
  label: string;
  progress: JobProgress;
}) {
  return (
    <progress
      aria-label={label}
      max={100}
      value={progress.kind === "determinate" ? progress.percent : undefined}
    />
  );
}
