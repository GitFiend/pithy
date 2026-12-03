# Working on Pithy

## How to treat instructions

My instructions are defaults with reasons, not laws. If one seems to be making the work harder than it should, or a case doesn't fit it, stop and say so instead of working around it. Tell me how you read it and what it's costing, and I'll say whether I meant it that way.

An instruction given for one task applies to that task, unless I say it should carry forward.

The language decisions in `design.md` each record why they were made. When a decision gets in the way, check whether its reason still holds for the case at hand, and raise it with me rather than contorting the code to fit.

## Technical debt

When you hit tech debt or friction in the code (duplicated logic, a workaround,
a place where a change had to be made in several spots, something that made the
task harder than it should have been), don't silently work around it. If the fix
is small and inside what you're already changing, fix it and say so. Otherwise,
finish the task and list what you found at the end, with where it is and what it
cost, so I can decide whether to address it. Adding to existing debt, such as
another copy of logic that already exists elsewhere, counts: call it out.
