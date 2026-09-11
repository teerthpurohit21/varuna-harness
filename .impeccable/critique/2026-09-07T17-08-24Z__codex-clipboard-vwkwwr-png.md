---
target: LinkedIn profile header screenshot
total_score: 22
max_score: 28
na_heuristics: 7,9,10
p0_count: 0
p1_count: 3
timestamp: 2026-09-07T17-08-24Z
slug: codex-clipboard-vwkwwr-png
---
Method: dual-agent (A: /root/linkedin_design_review; B: /root/linkedin_evidence_review)

## Design Health Score

| # | Heuristic | Score | Key issue |
|---|---|---:|---|
| 1 | Visibility of system status | 2 | Owner controls are numerous; no visible feedback states are shown. |
| 2 | Match system / real world | 4 | LinkedIn conventions and professional identity cues are immediately familiar. |
| 3 | User control and freedom | 3 | Edit affordances and labelled actions are visible, but compete for attention. |
| 4 | Consistency and standards | 4 | LinkedIn components and type hierarchy are consistent. |
| 5 | Error prevention | 3 | Clear labels reduce obvious missteps; error states are not represented. |
| 6 | Recognition rather than recall | 4 | Key identity and affiliation details are visible. |
| 7 | Flexibility and efficiency | n/a | Not an efficiency workflow for a profile reader. |
| 8 | Aesthetic and minimalist design | 2 | Cover, duplicate name, long headline, affiliations and controls compete. |
| 9 | Error recovery | n/a | No error-prone interaction is represented. |
| 10 | Help and documentation | n/a | Not materially applicable to recruiter scanning. |
| **Total** | | **22/28** | **Good foundation; first-fold positioning needs work.** |

## Design Specificity Verdict

The profile is professional but category-interchangeable. A strong, approachable headshot and familiar LinkedIn structure establish trust, but the dark stock cover repeats the profile name and the headline is a keyword list. The first viewport does not show a memorable applied-data/AI contribution or a proof route.

Deterministic scan: `detect.mjs` returned `[]` with exit code 0 (0 findings). That result is a false-negative limitation: the target is a PNG, not markup or UI source, so it cannot establish visual or accessibility quality. Browser evidence and overlays were skipped because the target was a static screenshot and no live DOM/browser surface was available.

## Overall Impression

The face and baseline credibility are already strong. The biggest opportunity is to turn the first recruiter scan from “student with relevant skills” into “entry-level candidate who has built evidence-backed data and AI products.”

## What’s Working

1. The warm, clear, professional headshot is an immediate trust asset.
2. Name, location, school and affiliation are easy to scan in a familiar layout.
3. Python, SQL, ML, RAG and Power BI are relevant search terms for data and AI roles.

## Priority Issues

### [P1] Generic, low-confidence positioning

**Why it matters:** “Aspiring Data Scientist & ML Engineer” plus a long tool list describes interest, not applied value or a clear role fit.

**Fix:** Use one target job family and an evidence-led proposition. Suggested headline:

`Entry-Level Data Scientist / ML Engineer | Python, SQL, ML & RAG | Building practical AI and analytics tools that turn data into decisions`

If applications target one role most strongly, lead with only that role.

### [P1] Cover image is decorative rather than distinctive

**Why it matters:** The dark generic analytics image uses the largest visual area but duplicates the name and does not differentiate the work. The text is likely to crop on mobile.

**Fix:** Use a simpler, high-contrast 1584×396 banner with `Applied Data & AI` and a small supporting line such as `Python · SQL · ML · RAG`; keep all essential text in the central safe area and remove the duplicated name.

### [P1] No visible proof route in the first recruiter scan

**Why it matters:** Claimed skills need a nearby project, deployment, dataset or outcome to be credible.

**Fix:** Open the About section with two proof-led lines and place three Featured items directly below it: ATLAS, RAG Teaching Assistant and Customer Behavior Analysis, with outcome-focused captions and live/demo links.

### [P2] Role and affiliation context are under-explained

**Why it matters:** A recruiter cannot tell the exact scope of the KayJay Global Solutions experience from the header alone.

**Fix:** In Experience, use a one-line role scope and 2–3 concrete bullets. Lead with measurable results when available; otherwise state the dataset, deliverable and decision supported.

### [P2] Dense headline and first-fold competition

**Why it matters:** Six distinct claims wrap across lines and will grow further at mobile widths. The header also contains four adjacent owner controls, icons and an unrelated nonprofit card.

**Fix:** Dismiss the nonprofit prompt in the owner view. Keep public-facing content concise: one role proposition, proof-led About opening and Featured cards. Validate the rewritten headline at 200% zoom and mobile width.

## Persona Red Flags

**Jordan — recruiter:** sees “Aspiring” and a tool list but no outcome or role priority in five seconds; must scroll to learn whether relevant work exists.

**Alex — time-poor hiring manager:** cannot distinguish whether the strongest fit is data analysis, data science, ML engineering or BI; has no immediate artifact behind the claimed skills.

**Casey — mobile viewer:** headline likely becomes several lines; cover text is vulnerable to crop; project proof arrives too late.

## Minor Observations

- “500+ connections” is light social proof but far weaker than an outcome or artifact link.
- The owner-only pencil and close icons should be verified for accessible labels, focus order and keyboard support in the live product.
- The close control looks smaller than a 44×44 mobile target; exact bounds and contrast need DOM/pixel validation, not screenshot inference.
- The small logos and `Contact info` link should be checked for WCAG AA contrast in the live page.

## Questions to Consider

- Which exact role should win when data scientist, ML engineer and BI analyst compete for headline space?
- What one contribution should a recruiter remember after closing the profile?
- Can every headline skill point to a visible project, deployment or decision it improved?
