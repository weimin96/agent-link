/** Native reads are observational. A failed read is not a new snapshot. A
 * successful write or a changed view, however, retires every older read. */
export class SnapshotOrder {
  private generation = 0;
  private sequence = 0;
  private applied = 0;
  private outcome = 0;

  retire() { this.generation++; }

  async read<T>(
    load: () => Promise<T>, current: () => boolean,
    apply: (value: T) => void, report: (error: unknown | null) => void,
  ): Promise<T | null> {
    const generation = this.generation, sequence = ++this.sequence;
    const live = () => generation === this.generation && current();
    let value: T;
    try { value = await load(); }
    catch (error) {
      if (!live() || sequence < this.outcome) return null;
      this.outcome = sequence;
      report(error);
      throw error;
    }
    if (!live() || sequence < this.applied) return null;
    this.applied = sequence;
    apply(value);
    // A slower success may supply the last usable state, not dismiss a
    // newer read failure. Only a new confirmed observation clears the error.
    if (sequence >= this.outcome) {
      this.outcome = sequence;
      report(null);
    }
    return value;
  }
}
