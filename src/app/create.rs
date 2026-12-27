//! `rosco init`: settles what a new project is. Every question has an option of
//! its own, so scripts are never asked anything.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::cli::InitArgs;
use crate::config::{Board, Libc, ProjectKind, ProjectLanguage, Target, Toolchain};
use crate::emulator;
use crate::init::{self, EmulatorChoice, EmulatorSetup, ProjectPlan, remembered};
use crate::prompt::{self, Choice};
use crate::toolchain::{self, Needs};

const DEFAULT_PROJECT_NAME: &str = "hello";

pub fn init(args: &InitArgs, parent: &Path) -> Result<()> {
    let (mut name, language_first) = split_positionals(&args.name)?;
    let mut answers = Answers {
        board: args.board,
        kind: args.kind,
        language: args.language.or(language_first),
        libc: args.libc,
        toolchain: args.toolchain.requested(),
        target: args.target,
        emulator: requested_emulator(args),
    };

    if !args.yes && prompt::is_interactive() {
        prompt::heading("Create a rosco project");
        if name.is_none() {
            name = Some(prompt::text("Project name", DEFAULT_PROJECT_NAME)?);
        }
        answers.complete()?;
        eprintln!();
    }

    let Some(name) = name else {
        bail!(
            "no project name; `rosco init hello` creates one, and `rosco init --help` \
             lists what else can be chosen"
        )
    };
    let plan = answers.into_plan()?;

    let destination = resolve_init_destination(parent, Path::new(&name))?;
    init::create(&plan, &destination)?;
    eprintln!("Created {}", destination.display());
    eprintln!("  {}", plan.describe());

    // Not being able to remember is no reason to fail.
    if let Err(error) = remembered::save(&plan) {
        eprintln!("  (these choices could not be remembered: {error:#})");
    }

    report_next_steps(&plan, &name);
    Ok(())
}

/// What is settled so far. The rest is asked about or takes its default.
struct Answers {
    board: Option<Board>,
    kind: Option<ProjectKind>,
    language: Option<ProjectLanguage>,
    libc: Option<Libc>,
    toolchain: Option<Toolchain>,
    target: Option<Target>,
    emulator: Option<EmulatorSetup>,
}

impl Answers {
    /// Settles the rest with the user: last time's answers, or a question for
    /// each.
    fn complete(&mut self) -> Result<()> {
        let last = remembered::load();
        match &last {
            Some(previous) if self.has_gaps() && use_previous(previous)? => {
                self.fill_from(previous);
                Ok(())
            }
            _ => self.ask(last.as_ref()),
        }
    }

    /// Leaves out the C library, which is never asked about.
    fn has_gaps(&self) -> bool {
        self.board.is_none()
            || self.kind.is_none()
            || self.language.is_none()
            || self.toolchain.is_none()
            || self.target.is_none()
            || self.emulator.is_none()
    }

    fn fill_from(&mut self, previous: &ProjectPlan) {
        self.board.get_or_insert(previous.board);
        self.kind.get_or_insert(previous.kind);
        self.language.get_or_insert(previous.language);
        self.toolchain.get_or_insert(previous.toolchain);
        self.target.get_or_insert(previous.target);
        self.emulator
            .get_or_insert_with(|| previous.emulator.clone());
    }

    /// Last time's answers start selected.
    fn ask(&mut self, last: Option<&ProjectPlan>) -> Result<()> {
        if self.board.is_none() {
            self.board = Some(BOARD.ask(last.map(|last| last.board))?);
        }
        if self.kind.is_none() {
            self.kind = Some(KIND.ask(last.map(|last| last.kind))?);
        }
        // A firmware is always assembly and always runs in the emulator.
        let firmware = self.kind == Some(ProjectKind::Firmware);
        if self.language.is_none() && !firmware {
            self.language = Some(LANGUAGE.ask(last.map(|last| last.language))?);
        }
        if self.toolchain.is_none() {
            self.toolchain = Some(TOOLCHAIN.ask(last.map(|last| last.toolchain))?);
        }
        if self.target.is_none() && !firmware {
            self.target = Some(TARGET.ask(last.map(|last| last.target))?);
        }
        if self.emulator.is_none() {
            self.emulator = Some(ask_emulator(last)?);
        }
        Ok(())
    }

    fn into_plan(self) -> Result<ProjectPlan> {
        let board = self.board.unwrap_or_default();
        let kind = self.kind.unwrap_or_default();
        let (language, target) = match kind {
            ProjectKind::Firmware => (ProjectLanguage::Asm, Target::Emulator),
            ProjectKind::Program => (
                self.language.unwrap_or(ProjectLanguage::C),
                self.target.unwrap_or_default(),
            ),
        };
        let libc = self
            .libc
            .unwrap_or_else(|| init::default_libc(board, kind, language));
        if libc == Libc::Newlib && !init::offers_libc(board, kind, language) {
            bail!("newlib is for C programs on the rosco_m68k; leave out --libc newlib");
        }
        Ok(ProjectPlan {
            board,
            kind,
            language,
            libc,
            toolchain: self.toolchain.unwrap_or_default(),
            target,
            emulator: self.emulator.unwrap_or_default(),
        })
    }
}

fn ask_emulator(last: Option<&ProjectPlan>) -> Result<EmulatorSetup> {
    let last = last.map(|last| &last.emulator);
    match EMULATOR.ask(last.map(EmulatorSetup::choice))? {
        EmulatorChoice::Docker => Ok(EmulatorSetup::Docker),
        EmulatorChoice::EachRun => Ok(EmulatorSetup::EachRun),
        EmulatorChoice::Program => {
            let suggestion = match last {
                Some(EmulatorSetup::Program(path)) => path.display().to_string(),
                _ => std::env::var(emulator::PROGRAM_ENV)
                    .unwrap_or_else(|_| emulator::DEFAULT_PROGRAM.to_string()),
            };
            let answer = prompt::text("Emulator path", &suggestion)?;
            Ok(EmulatorSetup::Program(PathBuf::from(answer)))
        }
    }
}

struct Question<T: 'static> {
    text: &'static str,
    answers: &'static [(T, Choice<'static>)],
}

impl<T: Copy + PartialEq> Question<T> {
    fn ask(&self, last: Option<T>) -> Result<T> {
        let choices: Vec<Choice> = self.answers.iter().map(|(_, choice)| *choice).collect();
        let chosen = prompt::select(self.text, &choices, self.starting_at(last))?;
        Ok(self.answers[chosen].0)
    }

    fn starting_at(&self, last: Option<T>) -> usize {
        last.and_then(|last| self.answers.iter().position(|(answer, _)| *answer == last))
            .unwrap_or(0)
    }
}

const fn answer<T: Copy>(
    value: T,
    label: &'static str,
    detail: &'static str,
) -> (T, Choice<'static>) {
    (value, Choice { label, detail })
}

const BOARD: Question<Board> = Question {
    text: "Board",
    answers: &[
        answer(
            Board::RoscoM68k,
            "rosco_m68k",
            "68010 board, C or assembly through the m68k toolchain",
        ),
        answer(
            Board::Rosco6502,
            "rosco_6502",
            "65C02 board, C or assembly through the cc65 tools",
        ),
    ],
};

const KIND: Question<ProjectKind> = Question {
    text: "Runs as",
    answers: &[
        answer(
            ProjectKind::Program,
            "A program",
            "the firmware boots the board, then loads and runs it",
        ),
        answer(
            ProjectKind::Firmware,
            "The firmware",
            "your code owns the machine from its reset vector",
        ),
    ],
};

const LANGUAGE: Question<ProjectLanguage> = Question {
    text: "Language",
    answers: &[
        answer(ProjectLanguage::C, "C", "a main() and the C library"),
        answer(
            ProjectLanguage::Asm,
            "Assembly",
            "the machine and nothing between you and it",
        ),
    ],
};

const TOOLCHAIN: Question<Toolchain> = Question {
    text: "Build with",
    answers: &[
        answer(
            Toolchain::Docker,
            "Docker",
            "the toolchain image; nothing to install",
        ),
        answer(
            Toolchain::Host,
            "This computer",
            "compilers on PATH; no container to start",
        ),
    ],
};

const TARGET: Question<Target> = Question {
    text: "Run on",
    answers: &[
        answer(
            Target::Hardware,
            "Hardware",
            "a board on the other end of a UART",
        ),
        answer(
            Target::Emulator,
            "Emulator",
            "the rosco emulator, with no hardware attached",
        ),
    ],
};

const EMULATOR: Question<EmulatorChoice> = Question {
    text: "Emulator",
    answers: &[
        answer(
            EmulatorChoice::Docker,
            "Docker",
            "the emulator image; nothing to install",
        ),
        answer(
            EmulatorChoice::Program,
            "This computer",
            "a build of it, saved in the project so no flag is needed",
        ),
        answer(
            EmulatorChoice::EachRun,
            "Decide each run",
            "ROSCO_EMULATOR, or rosco-emulator on PATH",
        ),
    ],
};

fn use_previous(previous: &ProjectPlan) -> Result<bool> {
    let summary = previous.describe();
    let choices = [
        Choice {
            label: "Previous setup",
            detail: &summary,
        },
        Choice {
            label: "New setup",
            detail: "answer the questions again",
        },
    ];
    Ok(prompt::select("Setup", &choices, 0)? == 0)
}

/// One argument is the name. Two are the older `init <language> <name>` form,
/// which the documentation of released versions still uses.
fn split_positionals(positionals: &[String]) -> Result<(Option<String>, Option<ProjectLanguage>)> {
    match positionals {
        [] => Ok((None, None)),
        [name] => Ok((Some(name.clone()), None)),
        [language, name] => {
            let language = [ProjectLanguage::C, ProjectLanguage::Asm]
                .into_iter()
                .find(|candidate| candidate.label() == language.to_ascii_lowercase())
                .with_context(|| {
                    format!(
                        "{language} is not a language; write `rosco init {name} --language c` \
                         or `rosco init c {name}`"
                    )
                })?;
            Ok((Some(name.clone()), Some(language)))
        }
        _ => bail!("too many names; `rosco init hello` creates one project"),
    }
}

fn requested_emulator(args: &InitArgs) -> Option<EmulatorSetup> {
    if let Some(path) = &args.emulator_path {
        return Some(EmulatorSetup::Program(path.clone()));
    }
    args.emulator_docker.then_some(EmulatorSetup::Docker)
}

fn report_next_steps(plan: &ProjectPlan, name: &str) {
    let needs = Needs::of_plan(plan);
    let missing = match plan.toolchain {
        Toolchain::Host => toolchain::missing(needs),
        Toolchain::Docker => Vec::new(),
    };
    if !missing.is_empty() {
        let names: Vec<&str> = missing.iter().map(|tool| tool.command).collect();
        eprintln!("\nNot on PATH yet: {}", names.join(", "));
        for (index, hint) in toolchain::install_hints(needs).iter().enumerate() {
            let lead = if index == 0 { "" } else { "or: " };
            eprintln!("  {lead}{hint}");
        }
    }

    if let EmulatorSetup::Program(path) = &plan.emulator
        && !emulator_present(path)
    {
        eprintln!("\nNo emulator at {} yet.", path.display());
        eprintln!(
            "  `rosco config set --local emulator.program <path>` points the project at one."
        );
    }

    eprintln!("\nNext:");
    eprintln!("  cd {name}");
    match (plan.kind, plan.target) {
        (ProjectKind::Firmware, _) => {
            eprintln!("  rosco run                        # boots the machine on your ROM");
            eprintln!("\nA board reads its firmware from a ROM chip, so this one runs in the");
            eprintln!("emulator. Burning the image to an EEPROM is what puts it on hardware.");
        }
        (_, Target::Emulator) => eprintln!("  rosco run"),
        (_, Target::Hardware) => {
            eprintln!("  rosco run --port /dev/ttyUSB0    # or COM3 on Windows");
            eprintln!("  rosco run --emulator             # with no board on the desk");
        }
    }
}

/// A bare name is looked up on `PATH`, as running it would.
fn emulator_present(path: &Path) -> bool {
    if path.components().count() > 1 {
        return path.is_file();
    }
    path.is_file() || toolchain::available(&path.display().to_string())
}

fn resolve_init_destination(parent: &Path, path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()
        .context("could not determine current directory")?
        .join(parent)
        .join(path)
        .components()
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::ToolchainArgs;

    #[test]
    fn a_question_opens_on_the_answer_it_was_given_last_time() {
        assert_eq!(BOARD.starting_at(Some(Board::Rosco6502)), 1);
        assert_eq!(TARGET.starting_at(Some(Target::Hardware)), 0);
        // Nothing remembered leaves the first entry selected.
        assert_eq!(TOOLCHAIN.starting_at(None), 0);
    }

    fn no_answers() -> Answers {
        Answers {
            board: None,
            kind: None,
            language: None,
            libc: None,
            toolchain: None,
            target: None,
            emulator: None,
        }
    }

    #[test]
    fn a_c_program_gets_the_full_c_library_unless_told_otherwise() {
        assert_eq!(no_answers().into_plan().unwrap().libc, Libc::Newlib);

        let bundled = Answers {
            libc: Some(Libc::Bundled),
            ..no_answers()
        };
        assert_eq!(bundled.into_plan().unwrap().libc, Libc::Bundled);
    }

    #[test]
    fn a_project_without_a_choice_of_c_library_is_not_given_one() {
        for answers in [
            Answers {
                board: Some(Board::Rosco6502),
                ..no_answers()
            },
            Answers {
                language: Some(ProjectLanguage::Asm),
                ..no_answers()
            },
            Answers {
                kind: Some(ProjectKind::Firmware),
                ..no_answers()
            },
        ] {
            assert_eq!(answers.into_plan().unwrap().libc, Libc::Bundled);
        }
    }

    #[test]
    fn the_previous_setup_does_not_bring_back_the_bundled_libraries() {
        let previous = Answers {
            libc: Some(Libc::Bundled),
            ..no_answers()
        }
        .into_plan()
        .unwrap();

        let mut answers = no_answers();
        answers.fill_from(&previous);
        assert_eq!(answers.into_plan().unwrap().libc, Libc::Newlib);
    }

    fn init_args() -> InitArgs {
        InitArgs {
            name: Vec::new(),
            board: None,
            kind: None,
            language: None,
            libc: None,
            target: None,
            emulator_docker: false,
            emulator_path: None,
            toolchain: ToolchainArgs::default(),
            yes: false,
        }
    }

    #[test]
    fn nothing_said_about_the_emulator_writes_nothing_down() {
        assert_eq!(requested_emulator(&init_args()), None);
    }

    #[test]
    fn the_emulator_can_be_settled_on_the_command_line_either_way() {
        assert_eq!(
            requested_emulator(&InitArgs {
                emulator_docker: true,
                ..init_args()
            }),
            Some(EmulatorSetup::Docker)
        );
        assert_eq!(
            requested_emulator(&InitArgs {
                emulator_path: Some("/opt/rosco/rosco".into()),
                ..init_args()
            }),
            Some(EmulatorSetup::Program("/opt/rosco/rosco".into()))
        );
    }

    #[test]
    fn a_bare_command_name_counts_as_present_when_it_can_be_run() {
        // Nothing is asserted about this machine's PATH, only that a name is
        // looked up rather than being called a missing file.
        assert!(!emulator_present(Path::new("/nowhere/at/all/rosco")));
        assert_eq!(
            emulator_present(Path::new("cargo")),
            toolchain::available("cargo")
        );
    }

    #[test]
    fn one_name_is_the_project_and_two_are_the_older_form() {
        assert_eq!(
            split_positionals(&["hello".to_string()]).unwrap(),
            (Some("hello".to_string()), None)
        );

        let (name, language) =
            split_positionals(&["asm".to_string(), "hello".to_string()]).unwrap();
        assert_eq!(name.as_deref(), Some("hello"));
        assert_eq!(language, Some(ProjectLanguage::Asm));
    }

    #[test]
    fn a_first_word_that_is_not_a_language_says_what_both_forms_look_like() {
        let error = split_positionals(&["hullo".to_string(), "hello".to_string()])
            .unwrap_err()
            .to_string();

        assert!(error.contains("--language c"), "{error}");
        assert!(error.contains("rosco init c hello"), "{error}");
    }
}
