# Design

## Context

See proposal.md for why. The band head of Month, Quarter and Year is drawn by one function. It builds the title from the period's name, `so far` for the current period and the filter, then clears it for a complete month without a filter. The Sessions toolbar has two widths today: under 1,240 points the agent pills drop their names, and under 1,100 points they fold into the picker. The inspector uses the 1,100 width too.

## Goals / Non-Goals

**Goals:**
- One title rule for the three periods.
- No pill without its name.

**Non-Goals:**
- The inspector's width rule, which stays at 1,100 points.
- The look of the pills and the picker.

## Decisions

- The band head clears the title for any complete period without a filter, not only for Month. Alternative: keep a title for Year, since a year without `so far` is rare. Rejected: one rule is simpler, and the review asks Quarter and Year to act as Month.
- The agent pills fold into the picker under 1,240 points, and the pill form with only a dot and a count goes away, so its code goes too. Alternative: keep the dot-only form for a later width. Rejected: no width shows it any more.
- The fold width is its own constant, apart from the inspector's 1,100, so the two rules can change one without the other.

Log fields and agent versions: none; the change reads no log field. Parse time: no effect; the change is in drawing only.

## Risks / Trade-offs

- [Between 1,100 and 1,240 points the user picks an agent in a menu, not with one click] → The picker shows each agent with its count, and the names were not readable there before.
- [A past quarter has no title, so the page starts with the tiles] → Month has done so since polish-desk-specified, and the bar names the period.
