# Terminal rollback recovery proves the live drain is gone

- Status: accepted
- Number until January 2027: D037

A rollback can finalize its durable record before releasing the live drain. Retrying only the disk-barrier refresh could then delete the sole recorded capability while admission stayed closed. Terminal rolled-back recovery now releases with the recorded revision and capability, tolerates an already absent hold, and requires status to report `drain_not_held` before refreshing the barrier and expunging the record. Every other status or transport result retains the record for an explicit retry; no service action is repeated.
