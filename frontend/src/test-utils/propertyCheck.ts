import type {Parameters} from 'fast-check';

// fast-check prints a shrunk counterexample plus its seed and path on failure.
// Reproduce just that property:
// FC_SEED=123 FC_PATH="2:0:1" pnpm exec vitest run path/to/file.property.test.ts -t 'name of failed property'
// The optional environment override keeps the usual test suite unchanged.
export function propertyCheck(numRuns: number): Parameters<unknown> {
  const env = (globalThis as {process?: {env: Record<string, string | undefined>}}).process?.env;
  const seed = env?.FC_SEED;
  if (seed !== undefined && (!/^-?\d+$/.test(seed) || !Number.isSafeInteger(Number(seed)))) {
    throw new Error('FC_SEED must be an integer');
  }
  return {
    numRuns,
    ...(seed === undefined ? {} : {seed: Number(seed)}),
    ...(env?.FC_PATH === undefined ? {} : {path: env.FC_PATH}),
  };
}
