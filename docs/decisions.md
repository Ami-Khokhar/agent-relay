# Decisions

Each decision that constrains later work is one file in [decisions/](decisions/): its context,
the decision and its consequence. Read the ones for the part that you change:

```sh
git grep -il rollback docs/decisions
```

To record one, add a file with the decision as its name and its title, in the form of the files
that are there. It gets no number, so two people who add one at the same time do not disturb each
other. When the code does not do it yet, the status is `accepted, not built`. When a new
decision replaces one, move the old file to [superseded/](decisions/superseded/) and name the new
one in its status line. Older texts call a decision by a number, such as D154. Each file names the
number that it had.
