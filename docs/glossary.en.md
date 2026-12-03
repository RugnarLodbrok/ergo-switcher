# Glossary

## General

### `teach`

Manual correction with `switch_key` and the additional modifiers in `teach_modifiers`. The default is `Shift+Pause`. After a successful correction, `teach` adds the word to `learned-rules.toml` or increments its count.

### `stroke`

A pair consisting of a physical key code (`evdev::KeyCode`) and a flag indicating whether Shift is pressed (`shift: bool`). For example, pressing the `,` key with or without Shift produces two distinct `Stroke` values. The layout is stored separately in `WordStroke` and determines which character a `Stroke` produces.

### `Manual pause`

Pauses dictionary-based switching and pattern switching. You can toggle it with either of these controls.

- Pause/Unpause in the tray
- The hotkey (`Alt+Pause` by default)

### `Mouse pause`

Pauses dictionary-based switching and pattern switching briefly after mouse movement. The `mouse_motion_pause_ms` setting controls the duration and defaults to `500`.

## Word scoring

The automatic layout switching heuristic uses word scores to decide whether to switch layouts.

### `trie`

- At startup, the application builds a `trie` from the available dictionaries and adds a `␣` node at the end of each word.
- Each node stores `log_2(P)` for its prefix. The terminal `␣` nodes store scores for complete words, excluding their occurrences as prefixes of longer words.
- `T[word␣] <= T[word]`
- `T[word] < 0` by the properties of the logarithm.

#### Notation

- `T[word␣]` is the dictionary score for a complete word.
- `T[word]` is the dictionary score for a prefix.

### `trie2`

The `trie2` stores weights derived by summing counts from `learned-rules.toml` on their original scale. As in the `trie`, `␣` marks a complete word. The value at that terminal node serves as a learned adjustment to the dictionary score.

#### Notation

- `T2[word␣]` is the count for a complete word in `learned-rules.toml`.
- `T2[word]` is the sum of counts for words that share the prefix in `learned-rules.toml`.

### word delta-score / prefix delta-score / dscore

A `delta-score` is the score of a word or prefix in the alternative layout minus its score in the current layout. The terms `delta-score` and `dscore` refer to `D[]` or `d[]`, depending on context.

For example, with `ru` as the current layout and `us` as the alternative layout, the same keystrokes produce `цщкв` and `word`, respectively.

- `D[цщкв] = d[цщкв] + d2[цщкв]` is the total delta-score used in the switching decision.
- `d[цщкв] = T[word] - T[цщкв]` is the dictionary delta-score.
- `d2[цщкв] = T2[word] - T2[цщкв]` is the learned adjustment, or the delta-score from `learned-rules.toml`.

Both `word` and `цщкв` are in the dictionary, with a much lower weight for `цщкв`.

- `T[цщкв] << T[word]`
- `d[цщкв] > threshold > 0`

### `ambiguous word` / `ambiguous word chain`

- A word can have a positive `dscore` below `threshold`.
- If its score is above `ambiguity_score_floor`, the switcher marks it as an `ambiguous word`.
- The switcher defers the decision until the next word and adds the ambiguous word's `dscore` to that word's `dscore`.
- If the next word triggers a switch, the switch also applies to the preceding ambiguous words.
- Consecutive ambiguous words form an `ambiguous word chain`.

## Punctuation

The `punctuation` setting defines which characters count as punctuation.

```toml
punctuation = '[`~<>\p{P}]'
```

### `punctuation protection`

Blocks dictionary-based automatic switching when the entire token in the current layout consists of characters matched by `punctuation`.

- **When it applies** — While typing and on the first trailing space. The token is checked without the space.
- **Example** — With the default setting, `;` in US stays as typed even if `ж` in RU exceeds the dictionary threshold.
- **Available switching methods** — Automatic switching through `switch_rules` and manual correction.

### strong punctuation / strong pnt

Depending on context, `strong punctuation` can refer to either of the following.

- A `Stroke` that produces punctuation in every active layout.
- The character that such a `Stroke` produces in a given layout.

### weak punctuation / weak pnt

Depending on context, `weak punctuation` can refer to either of the following.

- A `Stroke` that produces punctuation in at least one available layout and a character outside the punctuation set in another.
- A punctuation character for which every `Stroke` that produces it in a given layout is weak punctuation.

### semi-strong punctuation / semi-strong pnt

A punctuation character that can be typed in a given layout with either a strong punctuation `Stroke` or a weak punctuation `Stroke`. This distinction matters when indexing text keys in `trie2`, where the original `Stroke` is unknown.
