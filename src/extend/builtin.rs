//! Skills compiled into the binary, so they work on a clean machine.

/// `(name, full SKILL.md text)`.
pub const SKILLS: &[(&str, &str)] = &[
    ("frontend", include_str!("../../assets/skills/frontend/SKILL.md")),
    ("backend", include_str!("../../assets/skills/backend/SKILL.md")),
    ("harness-lessons", include_str!("../../assets/skills/harness-lessons/SKILL.md")),
    ("yama", include_str!("../../assets/skills/yama/SKILL.md")),
    ("shani", include_str!("../../assets/skills/shani/SKILL.md")),
];
