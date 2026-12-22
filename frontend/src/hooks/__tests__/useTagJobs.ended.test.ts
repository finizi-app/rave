import { describe, expect, it } from "vitest";
import { endedSince } from "../useTagJobs";
import { jobsStartedHere } from "../useBulkJobs";
import type { TagJob } from "@/types/generated/TagJob";
import type { TagJobsResponse } from "@/types/generated/TagJobsResponse";

const job = (id: string, state: string) => ({ id, state }) as unknown as TagJob;
const list = (...jobs: TagJob[]) => ({ jobs }) as TagJobsResponse;

describe("endedSince", () => {
  it("is true for a job that was running and is over now", () => {
    expect(endedSince(list(job("a", "running")), job("a", "done"))).toBe(true);
  });
  it("is true for a job that ended before it was ever listed (a small bulk delete)", () => {
    expect(endedSince(list(), job("a", "done"))).toBe(true);
  });
  it("is false for a job that was already over, and for one still running", () => {
    expect(endedSince(list(job("a", "done")), job("a", "done"))).toBe(false);
    expect(endedSince(list(), job("a", "running"))).toBe(false);
  });
  it("on the first load, only for a job started from this page", () => {
    expect(endedSince(undefined, job("old", "done"))).toBe(false);
    jobsStartedHere.add("mine");
    expect(endedSince(undefined, job("mine", "done"))).toBe(true);
    jobsStartedHere.delete("mine");
  });
});
