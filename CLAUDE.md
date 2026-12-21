# Working on Pithy

## How to treat instructions

My instructions are defaults with reasons, not laws. If one seems to be making the work harder than it should, or a case doesn't fit it, stop and say so instead of working around it. Tell me how you read it and what it's costing, and I'll say whether I meant it that way.

An instruction given for one task applies to that task, unless I say it should carry forward.

The language decisions in `design.md` each record why they were made. When a decision gets in the way, check whether its reason still holds for the case at hand, and raise it with me rather than contorting the code to fit.

## Root causes and technical debt

Fix problems where they originate, not where they surface. Downstream patches
usually lead to more changes and more debt, because each affected place needs
its own and the original fault is still there.

**When the problem is what you're working on:** trace it to where the bad state
or wrong assumption first arises before changing anything. Needing a guard,
fallback or special case far from that point, or the same change in several
spots, suggests the real fix is upstream. Make the fix there, even if that means
changing shared code. If that makes the change much larger than the task
implied, stop and give me the options before patching or refactoring. If a
downstream patch is the right call, say so and name the actual cause.

**When it's something you come across along the way** (duplicated logic, an
existing workaround, something that made the task harder than it should have
been): don't silently work around it. If the fix is small and inside what you're
already changing, make it and say so. Otherwise, finish the task and list what
you found at the end, with where it is and what it cost, so I can decide whether
to address it.

Adding to existing debt, such as another copy of logic that already exists
elsewhere, counts: call it out.
