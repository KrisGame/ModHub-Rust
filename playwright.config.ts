const localWorkers = process.env.MODHUB_PLAYWRIGHT_WORKERS;
const workers = localWorkers === undefined ? undefined : Number(localWorkers);

if (workers !== undefined && (!Number.isSafeInteger(workers) || workers < 1)) {
  throw new Error("MODHUB_PLAYWRIGHT_WORKERS must be a positive integer");
}

export default workers === undefined ? {} : { workers };
