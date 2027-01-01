# Modeling the library

This chapter applies [Event Modeling](event-modeling.md) to the lending library
and arrives at the design that the
[Tutorial](../tutorial/01-first-command.md) implements: every event, command,
stream, and read model, with the specifications the code has to satisfy. It
dwells on the three choices a newcomer finds least obvious: lending records
two facts from one decision, returning has to discover one of its streams, and
reserving a returned copy is done by an automation that a single command could
have replaced. It assumes the two chapters before it.

## The domain

A public library lends physical copies of books to members. A copy is one
barcoded object: two copies of the same title are two different copies, and
the library tracks each one separately. The staff state these rules:

- Only a member can borrow a copy or place a hold on one.
- A member may have at most three open loans.
- A copy can be lent only when it is on the shelf: the library has acquired
  it, it is not out, and nobody else is ahead in line for it.
- A member who cannot borrow a copy now can place a hold on it. When the copy
  comes back, it is set aside for the member whose hold is next in line, and
  until that member borrows it nobody else can.

## The timeline

Brainstorming and ordering the events gives the story of one copy and the
members who want it:

```text
MemberJoined   CopyAcquired   CopyLent     HoldPlaced   CopyReturned   CopyReserved   CopyLent
                              LoanOpened                LoanClosed                    LoanOpened
--------------------------------------------- time ---------------------------------------------->
```

A member joins. The library acquires a copy. The copy is lent to the member,
which also opens a loan for them. While it is out, a second member places a
hold. The copy comes back, which closes the first member's loan. Because a hold
is waiting, the copy is reserved for the second member, who then borrows it.

Its eight kinds of event are the result of the first two steps of the workshop
described in the previous chapter. The steps that draw screens are skipped
here: the library's only screen is a desk terminal, and each command below
lists its inputs in place of one.

## Choosing the streams

An event model says which events exist and what produces them, and leaves open
how they are grouped into streams. Event sourcing adds that decision, and it
is made here, before the slices are specified, because each specification
names the streams its command reads.

The library has two kinds of thing with a history worth keeping separately:
members and copies. Each member gets a stream named `member-<id>` and each copy
a stream named `copy-<id>`. There is no stream per title, because no rule in
this model is about a title. There is no stream per loan either: a loan is a
relationship between a member and a copy, and each side of it is recorded in
the stream of the thing it describes.

An event belongs in the stream whose later decisions will need it. To place an
event, ask which question it helps answer and what that question is about.

| Event | Stream | The question it answers |
| --- | --- | --- |
| `MemberJoined` | member | Is this a member of the library? |
| `LoanOpened` | member | How many loans does this member have open? |
| `LoanClosed` | member | How many loans does this member have open? |
| `CopyAcquired` | copy | Does the library own this copy, and what is its title? |
| `CopyLent` | copy | Is this copy on the shelf? Who has it? |
| `CopyReturned` | copy | Is this copy on the shelf? |
| `HoldPlaced` | copy | Who is waiting for this copy, and in what order? |
| `CopyReserved` | copy | Is this copy set aside, and for whom? |

Lending produces a pair of events, `CopyLent` and `LoanOpened`, where you might
have expected one. A single act at the desk changes two subjects: the copy is
now out, and the member now has one more open loan. An event belongs to exactly
one stream, so one event could only put the fact in one of the two histories.
If lending were recorded only on the copy, counting a member's open loans would
mean searching every copy stream in the building. Recording a fact on each side
lets each stream answer its own questions. The same reasoning gives returning
its pair, `CopyReturned` and `LoanClosed`.

`HoldPlaced` lives in the copy's stream, although a member places it. The
question a hold answers is "who gets this copy next", which is asked about the
copy when it comes back. No rule in this model limits how many holds a member
may have, so the member's stream has no use for the fact. If the library later
added such a limit, placing a hold would record a fact in each stream, as
lending does.

Sorted into streams, the timeline looks like this, with the command that
produces each column above it. Member 12 borrows copy 7 and member 30 waits
for it:

```text
Command     JoinLibrary   AcquireCopy   LendCopy     PlaceHold    ReturnCopy     ReserveCopy    LendCopy

copy-7                    CopyAcquired  CopyLent     HoldPlaced   CopyReturned   CopyReserved   CopyLent
member-12   MemberJoined                LoanOpened                LoanClosed
member-30   MemberJoined                                                                        LoanOpened
```

A column with events in two rows is one decision that writes to two streams.
The read models are left out of the picture and are listed with
[the model](#the-model) at the end of the chapter.

## The slices

The model has eight slices: five state changes, one automation, and two state
views. Each is given with its specifications, and every specification is one
the Tutorial's code accepts or refuses exactly as written. The examples use
members 12, 30, and 45, and copy 7, a copy of *Dune*.

### Join the library

A librarian registers a new member. The command `JoinLibrary` carries the
member's identifier and name, reads that member's stream, and records
`MemberJoined` there.

```text
Given  (nothing)
When   JoinLibrary { member: member-12, name: Ada }
Then   MemberJoined { member: member-12, name: Ada }

Given  MemberJoined { member: member-12, name: Ada }
When   JoinLibrary { member: member-12, name: Ada }
Then   refused: already a member

Given  (nothing)
When   JoinLibrary { member: member-12, name: (blank) }
Then   refused: a member needs a name
```

### Acquire a copy

A librarian puts a new copy on the shelf. `AcquireCopy` carries the copy's
identifier (its barcode) and its title, reads the copy's stream, and records
`CopyAcquired` there.

```text
Given  (nothing)
When   AcquireCopy { copy: copy-7, title: Dune }
Then   CopyAcquired { copy: copy-7, title: Dune }

Given  CopyAcquired { copy: copy-7, title: Dune }
When   AcquireCopy { copy: copy-7, title: Dune }
Then   refused: this copy is already in the library
```

### Lend a copy

A librarian scans a member's card and a copy's barcode. `LendCopy` carries the
member, the copy, and today's date.

This decision needs both histories: the copy's stream says whether the copy is
on the shelf, and the member's stream says whether the member exists and has
fewer than three open loans. `LendCopy` therefore reads both streams, decides
once, and records `CopyLent` in the copy's stream and `LoanOpened` in the
member's stream together. This is the multi-stream decision described under
[the unit of consistency](event-sourcing.md#the-unit-of-consistency).

The due date is today's date plus the library's loan period of 21 days. Today's
date is an input to the command, for the reason given under
[Commands](event-sourcing.md#commands): a decision does not read a clock.

```text
Given  MemberJoined { member: member-12, name: Ada }
       CopyAcquired { copy: copy-7, title: Dune }
When   LendCopy { member: member-12, copy: copy-7, today: 2 March }
Then   CopyLent   { copy: copy-7, member: member-12, due: 23 March }
       LoanOpened { member: member-12, copy: copy-7, due: 23 March }
```

Each rule has an example in which it refuses. A Given lists only the events
that matter to the example, so the first one below shows the copy's side of an
earlier loan and leaves out the other member's stream.

```text
Given  MemberJoined { member: member-12, name: Ada }
       CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-30, due: 20 March }
When   LendCopy { member: member-12, copy: copy-7, today: 2 March }
Then   refused: the copy is not on the shelf

Given  MemberJoined { member: member-12, name: Ada }
       LoanOpened   { member: member-12, copy: copy-1, due: 10 March }
       LoanOpened   { member: member-12, copy: copy-2, due: 10 March }
       LoanOpened   { member: member-12, copy: copy-3, due: 10 March }
       CopyAcquired { copy: copy-7, title: Dune }
When   LendCopy { member: member-12, copy: copy-7, today: 2 March }
Then   refused: the member already has three open loans

Given  CopyAcquired { copy: copy-7, title: Dune }
When   LendCopy { member: member-12, copy: copy-7, today: 2 March }
Then   refused: not a member

Given  MemberJoined { member: member-12, name: Ada }
When   LendCopy { member: member-12, copy: copy-7, today: 2 March }
Then   refused: the copy is not on the shelf
```

The last example is a copy the library never acquired. It has no history, so
it is not on the shelf.

A reserved copy can be lent, but only to the member it is reserved for:

```text
Given  MemberJoined { member: member-30, name: Grace }
       MemberJoined { member: member-45, name: Edsger }
       CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       HoldPlaced   { copy: copy-7, member: member-30 }
       CopyReturned { copy: copy-7 }
       CopyReserved { copy: copy-7, member: member-30 }
When   LendCopy { member: member-45, copy: copy-7, today: 20 March }
Then   refused: the copy is reserved for another member
```

The same Given with `LendCopy` for member 30 succeeds and records the usual
pair of events.

A copy that has come back is spoken for from the moment it is returned, before
any `CopyReserved` is recorded. Lending looks at the holds as well as at where
the copy is, and refuses anyone but the member whose hold is next:

```text
Given  MemberJoined { member: member-30, name: Grace }
       MemberJoined { member: member-45, name: Edsger }
       CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       HoldPlaced   { copy: copy-7, member: member-30 }
       CopyReturned { copy: copy-7 }
When   LendCopy { member: member-45, copy: copy-7, today: 20 March }
Then   refused: the copy is reserved for another member

Given  MemberJoined { member: member-30, name: Grace }
       CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       HoldPlaced   { copy: copy-7, member: member-30 }
       CopyReturned { copy: copy-7 }
When   LendCopy { member: member-30, copy: copy-7, today: 20 March }
Then   CopyLent   { copy: copy-7, member: member-30, due: 10 April }
       LoanOpened { member: member-30, copy: copy-7, due: 10 April }
```

[Reserve a returned copy](#reserve-a-returned-copy) explains why this rule is
needed.

### Place a hold

A member asks to be next in line for a copy they cannot borrow now. `PlaceHold`
carries the member and the copy. It reads both streams and writes to one: the
member's stream says whether this is a member, the copy's stream says where
the copy is and who is already waiting, and `HoldPlaced` is recorded in the
copy's stream. The member's stream is a read-only stream here. It is still
part of the decision, so a change to it between the read and the write makes
the decision run again.

Holds are served in the order they were placed, which is the order of the
`HoldPlaced` events in the stream, so no separate queue position needs to be
stored. A hold has been served once the copy is reserved for its member or
lent to them.

```text
Given  MemberJoined { member: member-30, name: Grace }
       CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
When   PlaceHold { copy: copy-7, member: member-30 }
Then   HoldPlaced { copy: copy-7, member: member-30 }
```

Each refusal has its example:

```text
Given  CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
When   PlaceHold { copy: copy-7, member: member-30 }
Then   refused: not a member

Given  MemberJoined { member: member-30, name: Grace }
When   PlaceHold { copy: copy-7, member: member-30 }
Then   refused: the library does not own this copy

Given  MemberJoined { member: member-30, name: Grace }
       CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       HoldPlaced   { copy: copy-7, member: member-30 }
When   PlaceHold { copy: copy-7, member: member-30 }
Then   refused: the member is already waiting for this copy

Given  MemberJoined { member: member-30, name: Grace }
       CopyAcquired { copy: copy-7, title: Dune }
When   PlaceHold { copy: copy-7, member: member-30 }
Then   refused: the copy is on the shelf and can be borrowed now
```

The last refusal applies only when nobody is waiting. A copy that has come
back while a hold is waiting cannot be borrowed by anyone else, so another
member may join the line behind it:

```text
Given  MemberJoined { member: member-45, name: Edsger }
       CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       HoldPlaced   { copy: copy-7, member: member-30 }
       CopyReturned { copy: copy-7 }
When   PlaceHold { copy: copy-7, member: member-45 }
Then   HoldPlaced { copy: copy-7, member: member-45 }
```

### Return a copy

A copy comes back and the desk scans its barcode. That is all the desk knows:
`ReturnCopy` carries the copy and nothing about the member.

The outcome must still reach the member's stream, because the member's open
loan has to be closed or they would stay at their limit forever. Who the member
is has been recorded already, in the `CopyLent` event in the copy's history. So
the decision reads the copy's stream and learns from it which member has the
copy. It then reads that member's stream as well, and records `CopyReturned`
in the copy's stream and `LoanClosed` in the member's stream together.

The difference from lending is when the set of streams becomes known.
`LendCopy` names both streams in its input. `ReturnCopy` names one, and the
second is discovered from the history of the first. The guarantee is the same
in both cases: both streams are checked and written as one atomic step. The
Tutorial builds this in
[Discovering streams at run time](../tutorial/04-dynamic-streams.md).

```text
Given  MemberJoined { member: member-12, name: Ada }
       CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       LoanOpened   { member: member-12, copy: copy-7, due: 23 March }
When   ReturnCopy { copy: copy-7 }
Then   CopyReturned { copy: copy-7 }
       LoanClosed   { member: member-12, copy: copy-7 }

Given  CopyAcquired { copy: copy-7, title: Dune }
When   ReturnCopy { copy: copy-7 }
Then   refused: the copy is not out
```

### Reserve a returned copy

This slice is an automation. When a copy with a waiting hold has been returned,
the system sets it aside for the next member in line, and no person takes part.

Following the [automation pattern](event-modeling.md#automation), the slice has
a read model that lists outstanding work: copies that are on the shelf after a
return while a hold is waiting. A processor watches that list and issues
`ReserveCopy` for each copy on it. `ReserveCopy` carries only the copy. It
reads the copy's stream, and if the copy is on the shelf it finds the earliest
hold that has not been served and records `CopyReserved` for that member. The
`CopyReserved` event removes the copy from the list.

```text
Given  CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       HoldPlaced   { copy: copy-7, member: member-30 }
       CopyReturned { copy: copy-7 }
When   ReserveCopy { copy: copy-7 }
Then   CopyReserved { copy: copy-7, member: member-30 }
```

The processor reads a read model, which can lag or be delivered an event more
than once, so `ReserveCopy` may be issued for a copy that no longer needs it.
The command decides against the copy's stream, as every command does, and in
that case records nothing:

```text
Given  CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       HoldPlaced   { copy: copy-7, member: member-30 }
       CopyReturned { copy: copy-7 }
       CopyReserved { copy: copy-7, member: member-30 }
When   ReserveCopy { copy: copy-7 }
Then   (no events)
```

Recording nothing is a success here and never a refusal: the work was already
done.

#### The gap an automation leaves

An automation acts after the event that triggers it. Between `CopyReturned`
and `CopyReserved` the copy is on the shelf, member 30 is waiting, and nothing
yet says the copy is set aside. A lending rule that looked only at where the
copy is would let any member borrow it in that gap and jump the line. This is
the kind of in-between state that lending avoids by deciding about two streams
at once, so the model has to say what happens in it.

The library closes the gap in the lending rule specified under
[Lend a copy](#lend-a-copy): `LendCopy` refuses a returned copy to anyone but
the member whose hold is next, whether or not the reservation has been
recorded. If that member borrows the copy before the processor gets to it, the
loan serves their hold, and the `CopyLent` event takes the copy off the list:

```text
Given  CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       HoldPlaced   { copy: copy-7, member: member-30 }
       CopyReturned { copy: copy-7 }
       CopyLent     { copy: copy-7, member: member-30, due: 10 April }
When   ReserveCopy { copy: copy-7 }
Then   (no events)
```

What is left of the gap is a catalog that shows the copy on the shelf for a
moment before it shows it reserved.

There was a simpler design. The holds are in the copy's stream, which
`ReturnCopy` already reads, so `ReturnCopy` could have recorded `CopyReserved`
together with `CopyReturned` and `LoanClosed`, with no list, no processor, and
no gap. By the [previous chapter's rule](event-modeling.md#automation), that
one command is the better design, because it has all the information the
reaction needs. This book keeps reservation as an automation so that the
Tutorial has one to build, and
[Automations](../tutorial/06-automations.md#one-command-or-an-automation)
returns to the choice with the code in hand.

### Catalog

The catalog is a state view. It lists every copy with its title and its
status: on the shelf, out (with the due date), or reserved.

| Event | Effect on the catalog |
| --- | --- |
| `CopyAcquired` | Add the copy with its title, on the shelf |
| `CopyLent` | Mark the copy out, with the due date |
| `CopyReturned` | Mark the copy on the shelf |
| `CopyReserved` | Mark the copy reserved |

```text
Given  CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
Then   Catalog contains { copy: copy-7, title: Dune, status: out, due: 23 March }

Given  CopyAcquired { copy: copy-7, title: Dune }
       CopyLent     { copy: copy-7, member: member-12, due: 23 March }
       HoldPlaced   { copy: copy-7, member: member-30 }
       CopyReturned { copy: copy-7 }
       CopyReserved { copy: copy-7, member: member-30 }
Then   Catalog contains { copy: copy-7, title: Dune, status: reserved }
```

A read model is free to read events from any number of streams, and the
catalog reads from every copy stream. It carries no consistency obligations,
because nothing is decided against it.

### A member's open loans

The second state view shows, for one member, the copies they have out and when
each is due.

| Event | Effect on the member's open loans |
| --- | --- |
| `LoanOpened` | Add the copy with its due date |
| `LoanClosed` | Remove the copy |

```text
Given  LoanOpened { member: member-12, copy: copy-7, due: 23 March }
       LoanOpened { member: member-12, copy: copy-9, due: 25 March }
       LoanClosed { member: member-12, copy: copy-7 }
Then   Open loans for member-12 contains { copy: copy-9, due: 25 March }
```

## Checking completeness

Tracing each field to its origin confirms that the model is
[information complete](event-modeling.md#information-completeness), and shows
why some fields are where they are.

The due date in `CopyLent` and `LoanOpened` is computed from the `today` input
and the loan period. `LoanOpened` repeats the due date that `CopyLent` already
carries so that the open-loans read model can be derived from the member's
events alone.

The member in `LoanClosed` is not in the `ReturnCopy` input. It comes from the
earlier `CopyLent` event, which is why `CopyLent` must carry the member and why
returning must read the copy's history first.

The member in `CopyReserved` is not in the `ReserveCopy` input either. It comes
from the earliest `HoldPlaced` that has not been served, which is why
`HoldPlaced` carries the member.

The title in the catalog comes from `CopyAcquired`, the only event with a
title. For the open-loans read model to show titles as well as barcodes, it
would have to read `CopyAcquired` too, or `LoanOpened` would have to carry the
title. The model does neither, so open loans show the copy's identifier only.

The check also exposes what the model leaves out. Nothing records a member
failing to collect a reserved copy, so a reservation never expires, and
nothing removes a copy from the library. A real library needs both. They are
omitted here to keep the example small, and each would be added as a new slice
with its own events without changing the slices above.

## The model

These tables are the design the Tutorial implements. A stream marked
"discovered" is not named in the command's input and is found by reading
another stream. A stream marked "read only" is read for the decision and
never written by it.

| Slice | Pattern | Command | Streams read | Events recorded (stream) |
| --- | --- | --- | --- | --- |
| Join the library | State change | `JoinLibrary` | member | `MemberJoined` (member) |
| Acquire a copy | State change | `AcquireCopy` | copy | `CopyAcquired` (copy) |
| Lend a copy | State change | `LendCopy` | copy, member | `CopyLent` (copy), `LoanOpened` (member) |
| Place a hold | State change | `PlaceHold` | copy, member (read only) | `HoldPlaced` (copy) |
| Return a copy | State change | `ReturnCopy` | copy, member (discovered) | `CopyReturned` (copy), `LoanClosed` (member) |
| Reserve a returned copy | Automation | `ReserveCopy` | copy | `CopyReserved` (copy), or nothing |

| Slice | Pattern | Read model | Events read |
| --- | --- | --- | --- |
| Catalog | State view | Catalog: each copy's title and status (on the shelf, out and due when, or reserved) | `CopyAcquired`, `CopyLent`, `CopyReturned`, `CopyReserved` |
| A member's open loans | State view | Open loans: per member, each copy out and its due date | `LoanOpened`, `LoanClosed` |
| Reserve a returned copy | Automation | Copies awaiting reservation: copies on the shelf after a return, with a hold waiting | `HoldPlaced`, `CopyReturned`, `CopyLent`, `CopyReserved` |

Each event's stream is in the table under
[Choosing the streams](#choosing-the-streams). Its fields are:

| Event | Fields |
| --- | --- |
| `MemberJoined` | member, name |
| `LoanOpened` | member, copy, due date |
| `LoanClosed` | member, copy |
| `CopyAcquired` | copy, title |
| `CopyLent` | copy, member, due date |
| `CopyReturned` | copy |
| `HoldPlaced` | copy, member |
| `CopyReserved` | copy, member |

The Tutorial starts with the smallest slice:
[Record a first event](../tutorial/01-first-command.md).
