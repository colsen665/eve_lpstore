# Agent instructions

## Documents

Orchestration profile: ORCHESTRATION.md (multi-task runs with agents).

A new or changed plan task meets the task specification in ORCHESTRATION.md (fields T1–T9).

## Language

Records in this repository (`TODO.md`, the ADRs, the README, commit messages), and the agent
reports they are written from, are written to be checked.

- State an inference as an inference and an observation as an observation, and name which is which.
  The distinction has repeatedly mattered here, as when an arithmetic model of a layout passed its
  own tests while the rendered screen was broken.
- Report a claim that turned out to be wrong as a correction, plainly and early, where the claim
  was recorded.

## Verification

- Check numbers against the code or the running program before writing them down. Counts, sizes, and
  line numbers go stale, and a TODO that states a wrong number is worse than one that states none.
- Prefer an executed check over a reasoned one where either is cheap. If a harness is suspected
  rather than the program, say that the harness is the suspect and do not report the result either
  way.
- When formatting or linting is already inconsistent in the repo, compare against the baseline rather
  than requiring zero warnings, and do not reformat code the change did not touch.
