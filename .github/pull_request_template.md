<!-- Security issues: do not use this template. Report privately — see SECURITY.md. -->

## What

<!-- What changes, and why. Link the issue if there is one: Closes #123 -->

## How

<!-- The approach, and anything a reviewer would otherwise have to reverse-engineer from the diff. -->

## Testing

<!-- Which lane covers this, and what it asserts. `make check` runs them all. -->

- [ ] `make check` passes locally
- [ ] Unit tests beside the code for new behaviour
- [ ] `crates/cli/tests/` updated, if this changes a command's output or errors
- [ ] Tried against a venue by hand, if this touches a connector (say which, and testnet or paper)

## Notes

<!-- A deliberate shortcut (`ponytail:`), a follow-up out of scope. Delete if there is nothing. -->

---

<!-- The title and every commit are Conventional Commits: semantic-release builds the version and
     the changelog from them. e.g. feat(engine): fill stop orders at the worse of the gap -->
