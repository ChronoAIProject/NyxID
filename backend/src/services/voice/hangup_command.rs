const CHINESE: &[&[&str]] = &[
    &["挂吧", "掛吧"],
    &["挂了", "掛了"],
    &["挂了吧", "掛了吧"],
    &["挂断", "掛斷"],
    &["挂断吧", "掛斷吧"],
    &["挂电话", "掛電話"],
    &["挂电话吧", "掛電話吧"],
    &["挂断电话", "掛斷電話"],
    &["挂断电话吧", "掛斷電話吧"],
    &["挂断通话", "掛斷通話"],
    &["把电话挂了", "把電話掛了"],
    &["把电话挂断", "把電話掛斷"],
    &["把通话挂断", "把通話掛斷"],
    &["结束这通电话", "結束這通電話"],
    &["结束通话", "結束通話"],
    &["结束通话吧", "結束通話吧"],
    &["结束这次通话", "結束這次通話"],
];

const ENGLISH: &[&[&str]] = &[
    &["hang up", "hangup"],
    &["hang up the call", "hangup the call"],
    &["hang up now", "hangup now"],
    &["end the call"],
    &["end this call"],
    &["disconnect the call"],
    &["disconnect this call"],
];

/// Match complete call commands. Preserve quotes and question marks so that
/// an example or discussion of hanging up cannot become a control.
pub(super) fn forms(text: &str) -> Option<&'static [&'static str]> {
    if text.len() > 256 {
        return None;
    }
    let separator = |c: char| c.is_whitespace() || "，。！,!.、…".contains(c);
    let commands: Vec<_> = text
        .split(separator)
        .filter(|part| !part.is_empty())
        .collect();
    let chinese = commands.concat();
    let mut chinese = chinese.as_str();
    for fillers in [
        &["嗯", "呃", "哦", "啊"][..],
        &[
            "没事了",
            "沒事了",
            "没事",
            "沒事",
            "谢谢",
            "謝謝",
            "好了",
            "好的",
            "好",
        ][..],
        &[
            "你可以",
            "可以",
            "麻烦你",
            "麻煩你",
            "麻烦",
            "麻煩",
            "你",
            "请",
            "請",
        ][..],
        &["先", "就"][..],
    ] {
        if let Some(rest) = fillers
            .iter()
            .find_map(|filler| chinese.strip_prefix(filler))
        {
            chinese = rest;
        }
    }
    if let Some(without_goodbye) = chinese.strip_suffix("拜拜") {
        chinese = without_goodbye;
    }
    if let Some(forms) = CHINESE.iter().find(|forms| forms.contains(&chinese)) {
        return Some(forms);
    }
    let english = commands.join(" ").to_ascii_lowercase();
    let english = english.strip_prefix("please ").unwrap_or(&english);
    let english = english.strip_suffix(" please").unwrap_or(english);
    ENGLISH
        .iter()
        .find(|forms| forms.contains(&english))
        .copied()
}
