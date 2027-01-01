# Event modeling

An event model is a drawing of a whole system that the people who run the
business and the people who build it can both read and correct. This chapter
teaches you to read one: its building blocks, its four patterns, and the
specifications that go with each piece. It also shows why a design produced
this way turns directly into event-sourced code. You need the vocabulary of the
previous chapter, [Event sourcing from first principles](event-sourcing.md):
event, stream, command, and read model. If you already practice Event Modeling,
[EventCore for event modelers](../coming-from/event-modeling.md) maps each
pattern to the EventCore API and you can skip this chapter.

Event Modeling is a method for designing an information system, created by
Adam Dymitruk and described at
[eventmodeling.org](https://eventmodeling.org/posts/what-is-event-modeling/).
It describes a system by example: on a single timeline, it shows what
information enters the system, what facts the system records, and what
information it shows.

## The system as a timeline

An event model reads from left to right as a story. For the library, the story
begins when a member joins and a copy is put on the shelf, continues when the
copy is lent, and goes on to the return. Each step is placed to the right of
the steps it depends on, in horizontal lanes, one for each kind of building
block:

```text
 screens and     [ Desk: lend ]                      [ Catalog page ]
 automations           |                                    ^
                       v                                    |
 commands and      LendCopy                              Catalog
 read models           |                                    ^
                       v                                    |
 events          CopyLent, LoanOpened ----------------------+

                 ------------------- time ------------------>
```

Information flows down from a screen through a command into events, and back up
from events through a read model to a screen. Every feature of the system is
some part of that loop.

## The building blocks

**Events**, as defined in the previous chapter, sit in the bottom lane and form
the spine of the model: every other piece either produces events or is derived
from them.

**Commands** are the requests that change the system. Each command is drawn
with the input it carries and is connected to the events it records when it
succeeds.

**Read models**, which Event Modeling also calls views, are the information the
system presents. Each is connected to the events it is derived from.

**Screens** are sketches of the user interface, drawn in the top lane. A screen
shows the data a person sees, which comes from a read model, and the controls
they use, which issue a command. The sketch only needs to be detailed enough to
show which fields are displayed and which are entered.

**Automations** occupy the same top lane as screens and stand for the system
acting without a person: a background process that watches for work and issues
a command.

**External systems** appear where information crosses the system's edge, either
arriving from outside or being sent out.

## The four patterns

Every connection in an event model is an instance of one of four patterns.

### State change

A **state change** is a command that records events: a screen (or an
automation) issues a command, and the command, if accepted, produces one or
more events. "A librarian lends a copy" is a state change from the lending
screen, through `LendCopy`, to `CopyLent` and `LoanOpened`. This is the only
pattern through which facts enter the system by a decision.

### State view

A **state view** is a read model derived from events and shown somewhere:
events feed a read model, and the read model feeds a screen. The catalog page
is a state view over the events that say where each copy is, among them
`CopyAcquired`, `CopyLent`, and `CopyReturned`. A state view never changes the
system.

### Automation

An **automation** is a process that reacts to recorded events by issuing a
command, with no person involved. Event Modeling draws it as a loop: events
feed a read model that lists outstanding work (often described as a to-do
list), a processor reads that list, and for each item it issues a command whose
resulting events remove the item from the list.

The library's example involves a hold: a member can ask to be next in line for
a copy that is out. When that copy is returned, it should be set aside for the
waiting member without anyone pressing a button. The read model is "returned
copies with a waiting hold", the processor issues `ReserveCopy` for each one,
and the resulting `CopyReserved` event takes the copy off the list.

The pattern is built from the previous two: a state view feeding a state
change, with a processor standing where the person would be. That is why an
automation needs no new machinery, and why its command is specified and tested
like any other.

An automation acts after the fact, so between the triggering event and the
reaction other commands see a system in which the reaction has not happened
yet. Use the pattern when the reaction cannot be part of the command that
triggers it, because it waits on time passing or on another system. When one
command has all the information, one command is the better design, as
[Choose between one command and an automation](../concepts/design-guidelines.md#choose-between-one-command-and-an-automation)
explains.

### Translation

A **translation** brings information from an external system into your own. The
outside system has its own vocabulary and its own notion of what happened. A
translation receives what it reports and records it as an event in your
system's terms, so that everything downstream deals only with your own events.

The lending library as modeled in this book has no external systems. If it
joined an inter-library network that announced incoming transfers, a
translation would turn each announcement into the library's own
`CopyAcquired`, and the rest of the model would not need to know where the
copy came from.

## Slices

A **slice** is one instance of one pattern, cut vertically through the lanes:
one state change with its screen, command, and events, or one state view with
its events, read model, and screen. "Lend a copy" is a slice, and so are the
catalog and each automation.

The slice is the unit of work. Each one is small, has a clear definition of
done (its specification, described below), and depends on other slices only
through events. Two slices never call each other: the catalog slice knows that
`CopyLent` events exist and nothing about lending. A team can therefore build
slices in any order that the events allow, and in parallel, and a change
inside one slice cannot break another as long as the events keep their shape.

## A model laid out

Placed side by side in story order, slices make up the model. This is part of
the library's, with three state changes and the automation:

```text
               Lend a copy Place a hold Return a copy    Reserve a returned copy

screens and    [ Lending ]  [  Hold   ]  [ Returns ]          ( processor )
automations    [  desk   ]  [  form   ]  [  desk   ]         ^              |
                    |            |            |              |              |
                    v            v            v              |              v
commands and    LendCopy     PlaceHold   ReturnCopy   Copies awaiting  ReserveCopy
read models         |            |            |         reservation         |
                    v            v            v              ^              v
events          CopyLent    HoldPlaced  CopyReturned --------+        CopyReserved
               LoanOpened        |       LoanClosed          |
                                 +---------------------------+

              ------------------------------ time ------------------------------->
```

Each column is one slice, and the bottom lane read from left to right is the
story: a copy is lent, a second member places a hold on it, it comes back, and
it is reserved for the member who is waiting. In the automation's column,
`HoldPlaced` and `CopyReturned` feed the read model, the processor reads it and
issues `ReserveCopy`, and `CopyReserved` takes the copy off the list again
(that last arrow is left out of the sketch). The catalog state view from the
first sketch would sit above all of these events.

A model drawn in a workshop has the same layout with more detail: the screens
are sketches with their fields, and every command, event, and read model lists
its data. [Modeling the library](modeling-the-library.md) works through the
whole library slice by slice.

## Specifications

Each slice is specified by examples written in terms of the model's own pieces.
Because the pieces are events, commands, and read models, the examples need no
mention of databases, screens, or frameworks. One example is a **scenario**,
and the scenarios for a slice are its **specification**.

A state change is specified as **Given/When/Then**: given these events have
already happened, when this command is issued, then these events are recorded.

```text
Given  CopyAcquired { copy: copy-7, title: Dune }
       MemberJoined { member: member-12, name: Ada }
When   LendCopy { copy: copy-7, member: member-12, today: 2 March }
Then   CopyLent   { copy: copy-7, member: member-12, due: 23 March }
       LoanOpened { member: member-12, copy: copy-7, due: 23 March }
```

A rule is specified by the scenario in which it refuses. The outcome is the
refusal, and no events are recorded:

```text
Given  CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-30, due: 20 March }
       MemberJoined { member: member-12, name: Ada }
When   LendCopy { copy: copy-7, member: member-12, today: 2 March }
Then   refused: the copy is not on the shelf
```

A state view has no command, so it is specified as **Given/Then**: given these
events, the read model contains this.

```text
Given  CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
Then   Catalog contains { copy: copy-7, title: Dune, status: out, due: 23 March }
```

These scenarios are the acceptance criteria for the slice. They are also nearly
executable as written: a test appends the Given events, runs the command or the
projection, and compares the result with the Then.

## Information completeness

An event model is checked by following every field back to its origin, which
must be somewhere on the diagram:

- Every field of an event comes from the command that produced it, or is
  computed by the decision from the command's input and earlier events.
- Every field of a command comes from something the person entered on the
  screen, something the screen was already showing from a read model, or, for
  an automation, the read model that drives it.
- Every field of a read model comes from an event.

A model in which every field passes this check is **information complete**. The
check is mechanical, and it finds design gaps before any code exists.

Apply it to the scenarios above. The catalog shows a title, and the only event
carrying a title is `CopyAcquired`, so the catalog must read that event. If a
proposed screen showed the member's phone number and no event recorded one, the
check would fail, and the team would know that either joining must collect a
phone number or the screen must drop it.

The check also exposes inputs that nobody typed. `CopyLent` has a due date and
the lending screen has no due-date field, so the decision must compute it, from
the library's loan period and the date of the loan. That date is not on the
screen or in any read model either. It comes from the desk's surroundings at
the moment the command is issued, as does a newly generated identifier for a
new member. This book treats such values as a fourth source for a command's
fields, supplied by whoever issues the command, which is why `LendCopy` carries
`today`; [Commands](event-sourcing.md#commands) gives the reason the decision
does not read the clock itself.

## How a workshop proceeds

An event model is normally built by a group, in a room or on a shared
whiteboard, with the people who know the business working alongside those who
will build it. The method gives the work seven steps:

1. Brainstorm events.
2. Arrange the plot.
3. Sketch the storyboard.
4. Identify inputs.
5. Identify outputs.
6. Organize the events into lanes.
7. Elaborate scenarios.

The first two steps produce the timeline. Everyone writes down things that
happen in the system, in the past tense, without worrying about order or
duplicates; the only test is that each one is a fact the system would record.
The group then arranges the events in the order the story needs them and reads
the sequence aloud to check that it makes sense. Starting from events keeps the
conversation on what happens in the business, which everyone in the room can
judge.

Steps 3 to 5 build the upper lanes from that spine. Rough screens go above the
timeline to show where each piece of information is displayed and where it is
entered. Connecting a screen down to the events it leads to requires a command,
which makes explicit what the user supplies. Connecting events back up to a
screen requires a read model, which makes explicit what each screen needs to be
told.

Step 6 sorts the events into lanes for the parts of the system that can be
owned and changed independently. The method calls this applying Conway's law,
the observation that a system's structure follows the structure of the teams
that build it, so the lanes are drawn to match how the work is divided. The
library is small enough to need one events lane. The lanes can suggest kinds of
stream, but no step decides which stream an event is stored in or whether one
act must be recorded in two streams. That decision belongs to event sourcing,
and the next chapter makes it for the library under
[Choosing the streams](modeling-the-library.md#choosing-the-streams).

Step 7 gives each command and each read model its specification, including the
scenarios in which a command is refused. This is where rules that were only
spoken get written down, and it is the step most likely to send the group
backwards: writing a scenario often reveals a missing event or a field with no
source. The steps are therefore rarely performed once in strict sequence, and
the completeness check runs throughout and over the whole model at the end.

## Why it pairs with event sourcing

An event model and an event-sourced system are made of the same parts. The
events on the diagram are the events in the store. Each command on the diagram
becomes one piece of code that reads history, decides, and appends. Each read
model becomes one projector. An automation becomes a read model plus a small
process that issues a command. Nothing on the diagram has to be translated into
a different kind of thing, such as a table schema, before it can be built.

The specifications carry over in the same way. A Given/When/Then lists prior
events, a command, and resulting events, which are the input and output of
[handling a command](event-sourcing.md#commands), so the test for a slice is
its specification written in code.

Slices stay independent in the code for the reason they are independent on the
diagram: they share events and nothing else. A state change slice stays one
command in one place, however many streams its decision reads, when the command
can name its own streams as described under
[the unit of consistency](event-sourcing.md#the-unit-of-consistency).
