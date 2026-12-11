---
type: ADR
title: Mechanical Enforcement of Recurring Rules
description: Decides that a recurring rule a lint or script can check is enforced by that check, and records the language-neutral comment rules as the first instance.
tags:
  - enforcement
  - lint
  - comments
  - ai-coding
status: stable
---

# Mechanical Enforcement of Recurring Rules

## Context

Some rules for AI coding recur in every task, and a program can decide whether they hold. Comment style is one example. When such a rule exists only as prose in an instruction file, each agent must read it, remember it, and apply it by judgment. The rule then costs context in every session, and the result differs between agents and between runs. A reviewer has to find each violation by reading.

On 2026-12-10 the owner set the standard for these rules. A recurring rule that a lint or a script can process is handled by that check. The owner named this the standard principle for AI coding from then on.

The comment rules were the first rule set written under this principle. Their language-neutral specification existed only as an untracked draft. The Rust checker already implemented most of it, but the code does not state the parts that other languages and other projects need. This ADR keeps those parts.

## Decision

### The General Rule

When a rule meets both conditions below, enforce it with a check that a program runs. Do not rely on prose instructions to enforce it.

- The rule recurs. It applies to many tasks, not to one change.
- A lint or a script can decide mechanically whether the rule holds.

The check follows these requirements:

- The check lives in the repository and is under version control with the code it checks.
- The project's one existing check command runs it. Do not add a command that only some people run.
- A finding that the program can decide with certainty is an error, and an error fails the command. A finding that rests on a guess is a warning, and a warning does not fail the command.
- Each finding names the file, the line, and the rule code, and its message says how to fix the problem.
- The check ships with samples that must fail and samples that must pass. The samples run in the same command as the check.
- An exception is written next to the code it covers. It names the rule codes it skips and gives a reason.

Prose keeps two jobs. It explains why the rule exists, and it lists the rule codes and the exception format in the README or the contributing guide. A rule that needs judgment stays in prose.

### The Comment Rules as the First Instance

The comment rules apply the general rule to source comments. A comment states only the reason that the code cannot express. The code already says what it does, so the comment says why.

The rules stop four kinds of comment:

- A comment that restates the code.
- A comment that draws a divider or labels a block.
- A comment that records the development process. That information belongs in the commit message.
- A comment that points to a specification document. The pointer breaks when the document moves or changes.

#### Terms

| Term | Meaning |
| --- | --- |
| Comment group | The unit that the check examines. Consecutive single-line comments that each stand alone on a line form one group. One block comment is one group. |
| Trailing comment | A comment on a line that already holds code. A trailing comment does not join another comment. |
| File header | The first comment group in a file, when it comes before the first line of code. |
| Doc comment | A comment that language tools extract as API documentation, such as `///` in Rust, a docstring in Python, or `/** */` in JSDoc. |
| Tool directive | A comment written for a compiler, a linter, or a formatter, such as `@ts-expect-error`, `eslint-disable`, or `SAFETY:`. |
| Reason word | A word that signals a cause or a constraint, such as `because` or `otherwise`. |

#### Scope

- The check covers the source code, scripts, and tests that the project writes.
- The check skips third-party code, generated files, and its own test samples.
- No rule applies to a tool directive. The check skips it.
- W1 and W3 do not apply to a doc comment, because API documentation describes behavior. Every error rule and W2 still apply to a doc comment.
- Help text in a configuration file for people who are not engineers is exempt. An example is the operating notes at the top of a content data file. The project lists these files in its own documentation.

#### Error Rules

An error makes the check exit with a nonzero code, so the project's check command fails.

| Code | Rule | Detail |
| --- | --- | --- |
| C0 | An exception marker has no rule code or no reason. | The marker must list the rule codes to skip and give a reason. |
| C1 | The file header description is longer than one line. | The description takes one line. To add a reason, leave one empty comment line and then write the reason. The text after the empty line counts as a reason, and W1 applies to it. |
| C2 | A comment draws a divider. | A comment must not hold three or more of the same divider character in a row. The divider characters are `-`, `=`, `*`, `_`, `#`, and `~`. To separate regions, split the code into functions or files. |
| C3 | A comment records the development process or history. | A comment must not record a date, the person who decided, the decision process, an old name, or a temporary state. That information goes in the commit message or the plan. Each project defines its own history words. The date form `YYYY-MM-DD` is common to all projects. |
| C4 | A comment points to a specification document. | A comment must not use a document path, a section number, or a plan task code in place of an explanation. Write the reason in the comment. Each project defines its own pointer patterns. |
| C5 | A markup comment only labels a block. | A comment in HTML or a template language must hold a reason word. A comment that only acts as a heading is an error. A project with no markup source does not implement this rule. |

For C5, `<!-- Footer -->` is an error. A comment that explains why an attribute is present, such as a note that a screen reader would otherwise read an icon twice, is correct.

#### Warning Rules

A warning does not fail the check. The check can only guess from keywords whether a comment gives a reason, so it reports false positives. A person decides whether to rewrite the comment or to add the missing word to the reason word list.

When a comment group already has an error, the check reports no warning for that group.

| Code | Rule | Detail |
| --- | --- | --- |
| W1 | A comment has no reason word. | A comment group that stands alone on its lines holds no reason word. The comment may only restate the code. |
| W2 | A number in a comment repeats a number in the nearby code. | The number also appears as a literal in the code beside the comment, so the comment goes stale when someone changes the value. The check compares only integers of two or more digits and decimals. For a comment that stands alone, it compares the next 5 lines of code. For a trailing comment, it compares the code on the same line. |
| W3 | A trailing comment has no reason word. | The test is the same as for W1. The code differs so that a project can count and configure the two separately. |

For W3, `retries += 1; // add one to the retry count` is a warning.

#### Exception Marker

To break a rule on purpose, put an exception marker on the line before the comment. The marker is a comment of its own in this form:

```text
comment-lint-allow <code>[, <code>...]: <reason>
```

- The marker applies only to the comment group that starts on the next line.
- The marker skips only the rule codes that it lists. The other rules still apply.
- A marker with no code or no reason is a C0 error.
- The marker does not join a neighboring single-line comment in one group.
- The check prints the total number of markers at the end of its output, so that a reviewer sees the number change.

#### Check Order

The check runs these steps for each comment group, in order:

1. When the first line is a tool directive, skip the group.
2. When the first line is an exception marker, validate its form. A correct marker records the rules to skip. A malformed marker is reported as C0. Then go to the next group.
3. Check C2, C3, and C4.
4. When the group is the file header, check C1, and treat only the text after the empty line as reason text.
5. When the group is a markup comment, check C5.
6. When the group has no error after the skipped rules are removed, check W1 or W3, and then W2.
7. Report the findings that no marker skipped.

#### Per-Project Settings

These settings sit together as constants at the start of the check program, so that they are easy to adjust to the real comments.

| Setting | Content |
| --- | --- |
| Scan scope | The directories and file extensions to check, and the directories to skip. |
| Reason words | The words in the language that the project writes its comments in. For English comments, the list starts with `because`, `so that`, `otherwise`, `must`, `avoid`, `never`, `or else`, `unless`, and `since`. |
| History words | Used by C3. The project's own names for the people who decide, for old versions, and for phases. |
| Pointer patterns | Used by C4. The project's document directories, its section notation, and its task code format. |
| Tool directives | The opening strings of the compiler and tool directives that the project uses. |
| Exempt files | The help files written for people who are not engineers. |

#### Implementation Requirements

Language:

- Write the check in the project's main programming language, keep it in the project, and version it with the project.
- Avoid new dependencies. When the language's standard toolchain provides a parser, use it first.

Finding comments:

- The check must tell a comment from a string. A `//`, a `/*`, or a `#` inside a string is not a comment.
- Use the language's lexer first. When none is available, write a scanner that recognizes only strings, characters, and comments. Do not match line by line with regular expressions alone.
- When one file embeds several languages, scan each region in its own way and convert each position back to a line number in the original file.

Output:

- Print one finding per line in the form `<file>:<line> [<code>] <message>`. The file path is relative to the project root and always uses `/`.
- List errors and warnings separately. Each message says how to fix the problem.
- Print the total number of exception markers at the end.
- Exit with a nonzero code when there is an error. Exit with 0 when there are only warnings.

Reverse tests:

- The check ships with samples in two directories, `bad` and `good`.
- Each file name in `bad` starts with a rule code, such as `C2-divider`. The named rule must catch that file.
- No file in `good` may produce a finding. Each file type that the project uses needs at least one `good` sample.
- The reverse tests run in the same command as the check. The command fails when any sample differs from the expectation.

Project check flow:

- The project's one existing check command calls the check, such as `npm run check` or `cargo test`.
- The rule table and the exception marker format go in the project's README or contributing guide.

#### Comment Syntax by Language

| Language | Line and block comments | Doc comments | Notes for the implementation |
| --- | --- | --- | --- |
| Rust | `//`, `/* */` | `///`, `//!`, `/** */`, `/*! */` | Block comments nest. Recognize raw strings such as `r#"..."#` and byte strings, and tell a character literal from a lifetime. Treat `SAFETY:` as a tool directive. |
| TypeScript, JavaScript | `//`, `/* */` | `/** */` | Recognize template strings and regular expression literals. The comment range API of the TypeScript compiler can be used directly. |
| CSS | `/* */` | None | The language has only block comments, so groups are not merged. |
| HTML, template languages | `<!-- -->` | None | C5 applies. Scan each embedded `script` and `style` region as its own language. |
| Python | `#` | docstring | The `tokenize` module of the standard library can be used. Treat the encoding declaration, `type: ignore`, and `noqa` as tool directives. |
| Go | `//`, `/* */` | A `//` comment directly above a declaration | The `go/scanner` package of the standard library can be used. Treat a comment that starts with `//go:` and a build constraint as tool directives. |
| Shell, YAML, TOML | `#` | None | The shebang on the first line is not a comment. Do not scan the body of a here-document. |

#### Steps to Port to a New Project

1. Identify the project's main programming language and every file type that holds comments.
2. Decide the scan scope and the directories to skip.
3. Build the reason words, the history words, and the pointer patterns in the language of the project's comments.
4. Implement the comment scan, the grouping, and the nine rules. Leave out C5 when the project has no markup source.
5. Build the reverse test samples, with at least one `bad` sample for each rule.
6. Run the check once over the whole project and handle the existing findings as the next section describes.
7. Connect the check to the project's check command and write the rules in the README.

#### Existing Comments

The first run in a project usually reports many findings in existing comments. Choose one of these methods by project size, and record the choice in the README.

- Small project: fix every error at once and judge each warning. From then on the check scans the whole project.
- Large project: the error rules scan the whole project, and each existing error is fixed or given an exception marker. The warning rules check only the lines that differ from the main line of history, so that old warnings do not bury new ones.

With either method, do not delete a reason that is still useful only to pass the check.

Rule codes stay the same across projects. A code that starts with C is an error, and a code that starts with W is a warning. A project may add rules of its own, and a new rule takes a code that is not in use.

### Implementation in This Repository

`gal comment-gate` implements C0 to C4 and W1 to W3 for Rust source. The code is `crates/cli/src/gal/comment_gate.rs`. The reverse test samples are under `crates/cli/tests/fixtures/comment_gate/` in the `bad` and `good` directories. The command is in the verification command list of `.dev/project.md`, and `CONTRIBUTING.md` describes it.

This repository differs from the neutral rules in these points:

- C5 is not implemented. The check scans only Rust, and C5 applies to markup and template languages.
- C2 leaves out `#` as a divider character, because comments here quote Markdown headings such as `###`.
- C4 does not report a bare document path, because this code base reads and writes those files and must name them. It reports a path only after a pointer phrase such as "see" or "defined in".
- Plan task codes are left to the naming gate, which already blocks them.
- This repository uses the large-project method. Errors cover the whole tree. Warnings cover only the lines that differ from the base revision, unless `--all-warnings` is given.

## Consequences

A recurring mechanical rule no longer depends on each agent reading and remembering a prose instruction. Every runtime and every model gets the same result from the same check. The instruction files stay shorter, because they carry the reason and the rule table and not the enforcement.

Each such rule now costs a check program, its samples, and their maintenance. A keyword-based warning rule reports false positives, so a person must still judge warnings and extend the word lists.

The neutral comment rules are now tracked in this file. Another language or another project can implement them from this file without the Rust code.

This ADR binds this repository only. Applying the general rule to other projects needs an instruction outside this repository.

## Relationship to Earlier Decisions

ADR 05 rejects wording in place of executable enforcement for gates and evidence. This ADR applies the same direction to coding rules, and it adds the conditions that decide when a rule moves from prose to a check.
