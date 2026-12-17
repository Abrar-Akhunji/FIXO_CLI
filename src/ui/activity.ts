/**
 * One place for transient status while a task is running.
 * The loader registers a sink and paints the line in place.
 * With no sink, the line is printed once.
 */
type ActivitySink = (line: string) => void;

interface SinkLease {
  token: symbol;
  sink: ActivitySink;
}

let activeLease: SinkLease | null = null;

export function setActivitySink(next: ActivitySink | null): void {
  activeLease = next ? { token: Symbol("activity-sink"), sink: next } : null;
}

/**
 * Install a temporary activity renderer without allowing an older renderer to
 * clear a newer one when it stops. This matters when the full-screen session
 * takes ownership while an inline loader is still unwinding.
 */
export function leaseActivitySink(next: ActivitySink): () => void {
  const lease: SinkLease = { token: Symbol("activity-sink"), sink: next };
  activeLease = lease;
  return () => {
    if (activeLease?.token === lease.token) activeLease = null;
  };
}

export function reportActivity(line: string): void {
  if (activeLease) {
    activeLease.sink(line);
    return;
  }
  console.log(line);
}
