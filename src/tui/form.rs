//! The two forms of the `--tui` view: the filters, which decide what a run fetches and prices, and
//! the display filters, which only arrange what was priced. Each holds the text the user types and
//! turns it into `LpStoreOptions`. Whether the values name real things is decided later, by
//! `resolve` or `parse`.

use crate::report::{DEFAULT_DEPTH, DEFAULT_LP_BUDGET, Field, LpStoreOptions, OptionError};

/// Which of the two forms a [`FilterForm`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    /// The fields that change what is fetched, opened with `f` and at startup. Enter starts a run.
    Fetch,
    /// The fields that only arrange the priced offers: the depth, the LP budget, and the
    /// thresholds. Opened with `v`. Enter re-arranges the report on hand and never fetches.
    Display,
}

impl FormKind {
    /// The fields of this form, in the order it shows them and Tab moves through them, which is
    /// the order of [`Field::ALL`]. The fetch form ends with `Expire`, so the space toggle is always
    /// its final stop.
    pub fn fields(self) -> Vec<FormField> {
        let texts = Field::ALL
            .into_iter()
            .filter(|&field| self.holds(field))
            .map(FormField::Text);
        match self {
            FormKind::Fetch => texts.chain([FormField::Expire]).collect(),
            FormKind::Display => texts.collect(),
        }
    }

    /// Whether this form has a box for `field`: a field some form shows, on the side of
    /// [`Field::changes_fetch`] this form stands for.
    pub fn holds(self, field: Field) -> bool {
        field.in_form() && field.changes_fetch() == (self == FormKind::Fetch)
    }

    /// The form's title, as its border shows it.
    pub fn title(self) -> &'static str {
        match self {
            FormKind::Fetch => " Filters ",
            FormKind::Display => " Display filters ",
        }
    }
}

/// A field of a form: one of the options [`Field::in_form`] names, or the expire toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormField {
    Text(Field),
    Expire,
}

impl FormField {
    pub fn label(self) -> &'static str {
        match self {
            FormField::Text(field) => field.spec().form_label.unwrap_or_else(|| field.flag()),
            FormField::Expire => "Expire cache",
        }
    }
}

/// The fields being edited in one form, and the problems found when they were last applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterForm {
    pub kind: FormKind,
    pub focus: FormField,
    /// The text of every field, held as the options it stands for. A field typed empty is
    /// `Some("")` here and becomes unset in [`to_options`](Self::to_options).
    typed: LpStoreOptions,
    errors: Vec<(FormField, String)>,
    general_error: Option<String>,
}

impl FilterForm {
    /// The fetch form, holding the values `options` gives its fields.
    pub fn from_options(options: &LpStoreOptions) -> Self {
        Self::of_kind(FormKind::Fetch, options)
    }

    /// The display form, holding the values `options` gives its fields. The depth and the LP
    /// budget carry the values the view uses when they are not set, so the form shows what is in
    /// force; the thresholds stay empty, since an empty threshold is no threshold.
    pub fn display(options: &LpStoreOptions) -> Self {
        let mut form = Self::of_kind(FormKind::Display, options);
        form.typed
            .depth
            .get_or_insert_with(|| DEFAULT_DEPTH.to_string());
        form.typed
            .lp_budget
            .get_or_insert_with(|| DEFAULT_LP_BUDGET.to_string());
        form
    }

    fn of_kind(kind: FormKind, options: &LpStoreOptions) -> Self {
        let mut typed = LpStoreOptions {
            expire: options.expire,
            ..Default::default()
        };
        for field in Field::ALL.into_iter().filter(|&field| kind.holds(field)) {
            *typed.value_mut(field) = options.value(field).clone();
        }
        Self {
            kind,
            focus: kind.fields()[0],
            typed,
            errors: Vec::new(),
            general_error: None,
        }
    }

    /// The fetch form as the startup dialog shows it: the region carries the value the run would
    /// use when it is not set, so the user sees what is about to happen instead of a blank field
    /// standing for an invisible default. Every other field stays empty, because for those an
    /// empty field is the default, meaning all corporations or any security status, and writing
    /// one out would suggest a filter is in force when none is.
    pub fn from_options_with_defaults(options: &LpStoreOptions, region: &str) -> Self {
        let mut form = Self::from_options(options);
        form.typed.region.get_or_insert_with(|| region.to_string());
        form
    }

    /// The fields this form shows, in order.
    pub fn fields(&self) -> Vec<FormField> {
        self.kind.fields()
    }

    /// The options the form describes. Blank fields are unset. The options the form does not
    /// show come from `base`.
    pub fn to_options(&self, base: &LpStoreOptions) -> LpStoreOptions {
        let mut options = base.clone();
        for field in Field::ALL
            .into_iter()
            .filter(|&field| self.kind.holds(field))
        {
            *options.value_mut(field) = blank_to_none(self.value(field));
        }
        if self.kind == FormKind::Fetch {
            options.expire = self.typed.expire;
        }
        options
    }

    /// The text typed into `field`. Empty for the expire toggle, which has no text.
    pub fn text(&self, field: FormField) -> &str {
        match field {
            FormField::Text(field) => self.value(field),
            FormField::Expire => "",
        }
    }

    /// The text typed into the box for `field`.
    pub fn value(&self, field: Field) -> &str {
        self.typed.value(field).as_deref().unwrap_or("")
    }

    /// Replaces the text of the box for `field`. Its error, if it has one, stays until the user
    /// edits the box or the form is applied again.
    pub fn set_value(&mut self, field: Field, text: &str) {
        *self.typed.value_mut(field) = Some(text.to_string());
    }

    pub fn expire(&self) -> bool {
        self.typed.expire
    }

    fn text_mut(&mut self, field: FormField) -> Option<&mut String> {
        match field {
            FormField::Text(field) => Some(self.typed.value_mut(field).get_or_insert_default()),
            FormField::Expire => None,
        }
    }

    pub fn next_field(&mut self) {
        self.focus = step(&self.fields(), self.focus, 1);
    }

    pub fn previous_field(&mut self) {
        self.focus = step(&self.fields(), self.focus, -1);
    }
    /// Types `c` into the focused field. On the expire option, a space toggles it instead.
    pub fn type_char(&mut self, c: char) {
        let focus = self.focus;
        if focus == FormField::Expire {
            if c == ' ' {
                self.typed.expire = !self.typed.expire;
            }
            return;
        }
        if let Some(text) = self.text_mut(focus) {
            text.push(c);
        }
        self.clear_error(focus);
    }

    pub fn backspace(&mut self) {
        let focus = self.focus;
        if let Some(text) = self.text_mut(focus) {
            text.pop();
        }
        self.clear_error(focus);
    }

    pub fn clear_focused(&mut self) {
        let focus = self.focus;
        if let Some(text) = self.text_mut(focus) {
            text.clear();
        }
        self.clear_error(focus);
    }

    fn clear_error(&mut self, field: FormField) {
        self.errors.retain(|(error_field, _)| *error_field != field);
    }

    /// Keeps the problems `resolve` found, each beside its field. Problems that belong to no
    /// field are kept apart.
    pub fn set_errors(&mut self, errors: Vec<OptionError>) {
        self.errors.clear();
        self.general_error = None;
        for error in errors {
            if self.kind.holds(error.field) {
                self.errors
                    .push((FormField::Text(error.field), error.message));
            } else {
                self.general_error = Some(error.message);
            }
        }
    }

    pub fn error_for(&self, field: FormField) -> Option<String> {
        let messages: Vec<&str> = self
            .errors
            .iter()
            .filter(|(error_field, _)| *error_field == field)
            .map(|(_, message)| message.as_str())
            .collect();
        (!messages.is_empty()).then(|| messages.join("; "))
    }

    /// A note about the values as they stand, shown where a field error would be. Used for a saved
    /// filters file that could not be read: worth saying, but not a validation failure, so it does
    /// not stop Enter from applying. A later `set_errors` replaces it.
    // The browser keeps no filters file yet, so only the terminal has a note to show.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn set_note(&mut self, note: Option<String>) {
        self.general_error = note;
    }

    pub fn general_error(&self) -> Option<&str> {
        self.general_error.as_deref()
    }

    /// The name being typed into a name field, to match against the known names. In the
    /// corporations field, only the entry after the last comma counts.
    pub fn name_query(&self) -> Option<&str> {
        let FormField::Text(field) = self.focus else {
            return None;
        };
        let typed = self.value(field);
        let query = match field {
            Field::Lpstore => typed.rsplit(',').next().unwrap_or(""),
            Field::Region | Field::System | Field::AgentRegion | Field::AgentSystem => typed,
            _ => return None,
        };
        let query = query.trim();
        (!query.is_empty()).then_some(query)
    }
}

fn step(all: &[FormField], field: FormField, delta: isize) -> FormField {
    let index = all
        .iter()
        .position(|&candidate| candidate == field)
        .unwrap_or(0) as isize;
    let count = all.len() as isize;
    all[(index + delta).rem_euclid(count) as usize]
}

fn blank_to_none(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> FilterForm {
        FilterForm::from_options(&LpStoreOptions::default())
    }

    #[test]
    fn options_survive_a_round_trip() {
        let options = LpStoreOptions {
            lpstore: Some("Caldari Navy,Amarr Navy".to_string()),
            security: Some("0.5..0.7".to_string()),
            depth: Some("5".to_string()),
            cache_minutes: Some("30".to_string()),
            expire: true,
            ..Default::default()
        };
        let form = FilterForm::from_options(&options);
        assert_eq!(form.to_options(&options), options);
    }

    #[test]
    fn the_form_carries_only_its_own_fields() {
        // An option the form has no box for comes from the base on apply, whatever the form was
        // built from.
        let built_from = LpStoreOptions {
            tasks: Some("8".to_string()),
            cache_dir: Some("/tmp/a".to_string()),
            ..Default::default()
        };
        let base = LpStoreOptions {
            tasks: Some("2".to_string()),
            ..Default::default()
        };
        let options = FilterForm::from_options(&built_from).to_options(&base);
        assert_eq!(options.tasks.as_deref(), Some("2"));
        assert_eq!(options.cache_dir, None);
        for kind in [FormKind::Fetch, FormKind::Display] {
            for field in kind.fields() {
                assert_ne!(field.label(), "", "{field:?} has a label");
                if let FormField::Text(field) = field {
                    assert!(field.in_form());
                    assert!(kind.holds(field));
                }
            }
        }
    }

    #[test]
    fn the_two_forms_split_the_fields_by_whether_they_change_the_fetch() {
        let labels = |kind: FormKind| -> Vec<&str> {
            kind.fields().iter().map(|field| field.label()).collect()
        };
        assert_eq!(
            labels(FormKind::Display),
            [
                "Depth",
                "LP budget",
                "Min ISK/LP",
                "Max spread %",
                "Min imbalance",
                "Min volume",
                "Min profit",
            ]
        );
        let fetch = FormKind::Fetch.fields();
        assert_eq!(fetch.len(), 12);
        assert!(!fetch.contains(&FormField::Text(Field::Depth)));
        for field in Field::ALL.into_iter().filter(|field| field.in_form()) {
            assert_ne!(
                FormKind::Fetch.holds(field),
                FormKind::Display.holds(field),
                "{field:?} is on exactly one form"
            );
        }
        assert!(
            !Field::Sort.in_form(),
            "the sort is set on the command line and with s"
        );
    }

    #[test]
    fn the_display_form_shows_the_depth_and_budget_in_force_and_carries_only_its_own_fields() {
        let applied = LpStoreOptions {
            region: Some("Domain".to_string()),
            max_spread: Some("20".to_string()),
            expire: true,
            ..Default::default()
        };
        let mut form = FilterForm::display(&applied);
        assert_eq!(form.focus, FormField::Text(Field::Depth));
        assert_eq!(form.value(Field::Depth), "10");
        assert_eq!(form.value(Field::LpBudget), "1000");
        assert_eq!(form.value(Field::MaxSpread), "20");
        assert_eq!(form.value(Field::MinVolume), "", "no threshold is invented");
        assert_eq!(form.value(Field::Region), "", "not a display field");
        form.set_value(Field::MinVolume, "1k");
        form.set_value(Field::MaxSpread, " ");
        let options = form.to_options(&applied);
        assert_eq!(options.region.as_deref(), Some("Domain"));
        assert!(options.expire, "the fetch form's toggle is left alone");
        assert_eq!(options.min_volume.as_deref(), Some("1k"));
        assert_eq!(options.max_spread, None);
        assert_eq!(options.lp_budget.as_deref(), Some("1000"));
        form.previous_field();
        assert_eq!(
            form.focus,
            FormField::Text(Field::MinProfit),
            "Tab wraps within the display form"
        );
        form.set_errors(vec![
            OptionError {
                field: Field::MinVolume,
                message: "bad volume".to_string(),
            },
            OptionError {
                field: Field::Region,
                message: "bad region".to_string(),
            },
        ]);
        assert_eq!(
            form.error_for(FormField::Text(Field::MinVolume)).as_deref(),
            Some("bad volume")
        );
        assert_eq!(
            form.general_error(),
            Some("bad region"),
            "a field this form has no box for is a general error"
        );
    }

    #[test]
    fn blank_fields_are_unset_and_the_rest_comes_from_the_base() {
        let base = LpStoreOptions {
            verbose: true,
            ..Default::default()
        };
        let mut form = form();
        form.set_value(Field::Region, "   ");
        let options = form.to_options(&base);
        assert_eq!(options.region, None);
        assert_eq!(options.depth, None);
        assert!(options.verbose);
    }

    #[test]
    fn typing_and_backspace_edit_the_focused_field() {
        let mut form = form();
        // Focused by name rather than by stepping, so this does not move when the fields are regrouped.
        form.focus = FormField::Text(Field::Region);
        form.type_char('T');
        form.type_char('h');
        form.backspace();
        assert_eq!(form.value(Field::Region), "T");
    }

    #[test]
    fn space_toggles_the_expire_option_and_other_keys_do_not() {
        let mut form = form();
        form.previous_field();
        assert_eq!(form.focus, FormField::Expire);
        form.type_char(' ');
        assert!(form.expire());
        form.type_char('x');
        assert!(form.expire());
    }

    #[test]
    fn focus_wraps_around_the_fields() {
        let mut form = form();
        form.previous_field();
        assert_eq!(form.focus, FormField::Expire);
        form.next_field();
        assert_eq!(form.focus, FormField::Text(Field::Lpstore));
    }

    #[test]
    fn errors_sit_beside_their_fields() {
        let mut form = form();
        form.set_errors(vec![
            OptionError {
                field: Field::AgentDivision,
                message: "bad division".to_string(),
            },
            OptionError {
                field: Field::CacheMinutes,
                message: "bad minutes".to_string(),
            },
        ]);
        assert_eq!(
            form.error_for(FormField::Text(Field::AgentDivision))
                .as_deref(),
            Some("bad division")
        );
        assert_eq!(
            form.error_for(FormField::Text(Field::CacheMinutes))
                .as_deref(),
            Some("bad minutes")
        );
        assert_eq!(form.general_error(), None);
    }

    #[test]
    fn editing_a_field_clears_its_error() {
        let mut form = form();
        form.set_errors(vec![OptionError {
            field: Field::Lpstore,
            message: "not found".to_string(),
        }]);
        assert!(form.error_for(FormField::Text(Field::Lpstore)).is_some());
        form.type_char('x');
        assert_eq!(form.error_for(FormField::Text(Field::Lpstore)), None);
    }

    #[test]
    fn defaults_fill_the_region_only() {
        let options = LpStoreOptions {
            faction: Some("caldari".to_string()),
            ..Default::default()
        };
        let form = FilterForm::from_options_with_defaults(&options, "The Forge");
        assert_eq!(form.value(Field::Region), "The Forge");
        assert_eq!(form.value(Field::Depth), "", "the depth is a display field");
        // The filters keep their meaning of "no filter", so an empty field is not a value.
        assert_eq!(form.value(Field::Lpstore), "");
        assert_eq!(form.value(Field::Security), "");
        assert_eq!(form.value(Field::AgentLevel), "");
        assert_eq!(form.value(Field::AgentDivision), "");
        assert_eq!(form.value(Field::AgentType), "");
        assert_eq!(form.value(Field::System), "");
        assert_eq!(
            form.value(Field::Faction),
            "caldari",
            "a filter the command line set is still shown"
        );
    }

    #[test]
    fn a_value_from_the_command_line_beats_the_default() {
        let options = LpStoreOptions {
            region: Some("Domain".to_string()),
            depth: Some("25".to_string()),
            ..Default::default()
        };
        let form = FilterForm::from_options_with_defaults(&options, "The Forge");
        assert_eq!(form.value(Field::Region), "Domain");
        assert_eq!(FilterForm::display(&options).value(Field::Depth), "25");
    }

    #[test]
    fn the_prefilled_defaults_round_trip_back_to_options() {
        // Pre-filling must not invent a filter: the form has to give back options whose only
        // addition over the command line is the default region it was handed.
        let blank = LpStoreOptions::default();
        let form = FilterForm::from_options_with_defaults(&blank, "The Forge");
        let applied = form.to_options(&blank);
        assert_eq!(applied.lpstore, None);
        assert_eq!(applied.security, None);
        assert_eq!(applied.agent_level, None);
        assert_eq!(applied.agent_division, None);
        assert_eq!(applied.agent_type, None);
        assert_eq!(applied.faction, None);
        assert_eq!(applied.system, None);
        assert_eq!(applied.region.as_deref(), Some("The Forge"));
        assert_eq!(applied.depth, None);
    }

    #[test]
    fn a_note_shows_where_a_field_error_would() {
        let mut form = form();
        assert_eq!(form.general_error(), None);
        form.set_note(Some("filters.json is not valid JSON".to_string()));
        assert_eq!(form.general_error(), Some("filters.json is not valid JSON"));
        // A note is not a validation failure, so it must not stop the form from being applied.
        assert_eq!(form.error_for(FormField::Text(Field::Lpstore)), None);
    }

    #[test]
    fn a_validation_failure_replaces_the_note() {
        let mut form = form();
        form.set_note(Some("filters.json is not valid JSON".to_string()));
        form.set_errors(vec![OptionError {
            field: Field::Region,
            message: "no such region".to_string(),
        }]);
        assert_eq!(form.general_error(), None, "the note is gone");
        assert_eq!(
            form.error_for(FormField::Text(Field::Region)),
            Some("no such region".to_string())
        );
    }

    #[test]
    fn clearing_the_note_leaves_nothing_shown() {
        let mut form = form();
        form.set_note(Some("anything".to_string()));
        form.set_note(None);
        assert_eq!(form.general_error(), None);
    }

    #[test]
    fn name_queries_come_from_the_text_being_typed() {
        let mut form = form();
        form.set_value(Field::Lpstore, "Caldari Navy, Am");
        assert_eq!(form.name_query(), Some("Am"));
        form.set_value(Field::Lpstore, "Caldari Navy,");
        assert_eq!(form.name_query(), None);
        form.focus = FormField::Text(Field::Region);
        form.set_value(Field::Region, "The Fo");
        assert_eq!(form.name_query(), Some("The Fo"));
        form.focus = FormField::Text(Field::System);
        form.set_value(Field::System, "Jita");
        assert_eq!(form.name_query(), Some("Jita"));
        form.focus = FormField::Text(Field::Security);
        assert_eq!(form.name_query(), None);
    }

    #[test]
    fn the_market_fields_are_labelled_and_grouped_together() {
        assert_eq!(FormField::Text(Field::Region).label(), "Market region");
        assert_eq!(FormField::Text(Field::System).label(), "Market system");
        // Both names fit the dialog's label column, so grouping costs no layout change.
        let column = crate::tui::ui::LABEL_WIDTH;
        for field in FormKind::Fetch
            .fields()
            .into_iter()
            .chain(FormKind::Display.fields())
        {
            assert!(
                field.label().chars().count() <= column,
                "{:?} does not fit {} columns",
                field,
                column
            );
        }
        let position = |wanted| {
            FormKind::Fetch
                .fields()
                .iter()
                .position(|field| *field == wanted)
                .unwrap()
        };
        // The two that choose where prices come from sit side by side, after the corporation and
        // agent filters and before how the results are shown.
        assert_eq!(
            position(FormField::Text(Field::Region)) + 1,
            position(FormField::Text(Field::System))
        );
        assert!(
            position(FormField::Text(Field::Faction)) < position(FormField::Text(Field::Region))
        );
        assert!(
            position(FormField::Text(Field::System))
                < position(FormField::Text(Field::CacheMinutes))
        );
    }

    #[test]
    fn the_two_place_filters_sit_directly_below_security() {
        let names: Vec<&str> = FormKind::Fetch
            .fields()
            .iter()
            .map(|field| field.label())
            .collect();
        assert_eq!(
            &names[1..5],
            ["Security", "Agent region", "Agent system", "Agent level"],
            "the dialog order is what the request asked for: {names:?}"
        );
        let position = |field| {
            FormKind::Fetch
                .fields()
                .iter()
                .position(|candidate| *candidate == field)
                .unwrap()
        };
        assert_eq!(
            position(FormField::Text(Field::System)) + 1,
            position(FormField::Text(Field::CacheMinutes))
        );
        assert_eq!(
            position(FormField::Text(Field::CacheMinutes)) + 1,
            position(FormField::Expire)
        );
        assert_eq!(FormKind::Fetch.fields().len(), 12);
    }

    #[test]
    fn the_new_fields_round_trip_through_the_options() {
        let options = LpStoreOptions {
            agent_region: Some("Black Rise".to_string()),
            agent_system: Some("4-3L53".to_string()),
            cache_minutes: Some("90".to_string()),
            ..Default::default()
        };
        let form = FilterForm::from_options(&options);
        assert_eq!(form.value(Field::AgentRegion), "Black Rise");
        assert_eq!(form.value(Field::AgentSystem), "4-3L53");
        assert_eq!(form.value(Field::CacheMinutes), "90");
        let back = form.to_options(&LpStoreOptions::default());
        assert_eq!(back.agent_region, Some("Black Rise".to_string()));
        assert_eq!(back.agent_system, Some("4-3L53".to_string()));
        assert_eq!(back.cache_minutes, Some("90".to_string()));
    }

    #[test]
    fn blank_place_fields_are_no_filter() {
        let mut form = FilterForm::from_options(&LpStoreOptions::default());
        form.set_value(Field::AgentRegion, "   ");
        let options = form.to_options(&LpStoreOptions::default());
        assert_eq!(options.agent_region, None, "spaces are not a region");
    }

    #[test]
    fn cache_minutes_stays_blank_when_unset() {
        let form = FilterForm::from_options(&LpStoreOptions::default());
        assert_eq!(form.value(Field::CacheMinutes), "");
        assert_eq!(
            form.to_options(&LpStoreOptions::default()).cache_minutes,
            None,
            "blank leaves the existing default to resolve"
        );
    }

    #[test]
    fn both_place_fields_offer_name_matches() {
        let mut form = FilterForm::from_options(&LpStoreOptions {
            agent_region: Some("bla".to_string()),
            ..Default::default()
        });
        form.focus = FormField::Text(Field::AgentRegion);
        assert_eq!(form.name_query(), Some("bla"));
        form.focus = FormField::Text(Field::AgentSystem);
        form.set_value(Field::AgentSystem, "Jita");
        assert_eq!(form.name_query(), Some("Jita"));
    }

    #[test]
    fn tab_walks_the_places_without_skipping_or_repeating() {
        let mut form = FilterForm::from_options(&LpStoreOptions::default());
        form.focus = FormField::Text(Field::Security);
        form.next_field();
        assert_eq!(form.focus, FormField::Text(Field::AgentRegion));
        form.next_field();
        assert_eq!(form.focus, FormField::Text(Field::AgentSystem));
        form.next_field();
        assert_eq!(
            form.focus,
            FormField::Text(Field::AgentLevel),
            "the market fields stay where they were"
        );
        form.previous_field();
        assert_eq!(form.focus, FormField::Text(Field::AgentSystem));
    }

    #[test]
    fn typing_and_backspacing_land_in_the_right_box() {
        let mut form = FilterForm::from_options(&LpStoreOptions::default());
        form.focus = FormField::Text(Field::AgentSystem);
        for c in "Jita".chars() {
            form.type_char(c);
        }
        assert_eq!(form.value(Field::AgentSystem), "Jita");
        form.backspace();
        assert_eq!(form.value(Field::AgentSystem), "Jit");
        form.clear_focused();
        assert_eq!(form.value(Field::AgentSystem), "");
        assert_eq!(
            form.value(Field::AgentRegion),
            "",
            "the other box is untouched"
        );
    }

    #[test]
    fn a_problem_about_an_agent_place_lands_on_its_field() {
        let mut form = FilterForm::from_options(&LpStoreOptions::default());
        form.set_errors(vec![
            OptionError {
                field: Field::AgentRegion,
                message: "Region 'Nope' not found".to_string(),
            },
            OptionError {
                field: Field::AgentSystem,
                message: "Unknown --agent-system 'Nope'".to_string(),
            },
        ]);
        assert_eq!(
            form.error_for(FormField::Text(Field::AgentRegion)),
            Some("Region 'Nope' not found".to_string())
        );
        assert_eq!(
            form.error_for(FormField::Text(Field::AgentSystem)),
            Some("Unknown --agent-system 'Nope'".to_string())
        );
        assert_eq!(
            form.error_for(FormField::Text(Field::Region)),
            None,
            "the market fields stay clean"
        );
    }
}
