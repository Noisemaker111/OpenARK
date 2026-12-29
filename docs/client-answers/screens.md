# Screens

Family `screens` has ARK lay out and paint every screen it has cooked, whole, on a glass of 1920 by 1080 (`screen_questions.py`):
the tree is made from the cooked file with ARK's own constructors, `SynchronizeProperties` and `RebuildWidget`, and
`SWidget::Paint` of its first element writes down what it draws. One answer is one thing drawn: its layer, place, size, turn,
clip, colour, picture and how that is cut, or its text, font and size; for an element that draws by itself, each picture on its
canvas. Ours is `slate_paint.blood`, which the client shows its screens with (`slate_show.blood`). A cooked screen is exact when
everything on it is the same. Nothing of the game itself is on them: a list is empty and a text is the asset's own.

`tools/client-answers.sh SWidget::Paint` compares them in under a minute; the files come from the free server
(`tools/screen-files.sh`). Painting them all again takes ARK's code an hour, one screen a few seconds:
`python client-answers/screen_questions.py <out.jsonl> <part of a screen's name>`.

The same answers prove the functions they hang on: [reached.md](reached.md).

Seven still differ. Four have texts in a font *file*: ours are as wide as the file says, and ARK's FreeType then fits some letters
to the pixels and makes them one wider or narrower (`CookingUI`, `SubtitlesUI`, `SponsoredModsUI`, `AdminManagement`); two have texts with
colours or pictures inside (`TutorialUI`, `PauseMenu`); and of `ToolTipWidgetPrimalDinoExtended` we also draw the texts on its
bars, which the answers do not hold.

## What changes a screen, and what its elements say

`client-answers/change_questions.py` calls ARK's own functions on the elements of a screen that stands. It reads from the
client's list every function an element has whose inputs are plain values (`UWidget::SetRenderAngle`,
`USizeBox::ClearWidthOverride`, `UScrollBox::GetScrollMax`), makes the inputs from their kinds, calls each on one element after
another until it moved something on two, and has ARK paint the screen again. The answer is what is then on it; of a function that
gives something back it is that, as the screen opens and after each change. Nobody lists a function there. Ours are the functions
of `umg_change.blood`, asked in `stock_answers_changes.blood`, and the client changes its screens with the same ones.

A change that shows nowhere but in what another function says is proven by that one: asked on one element with two inputs, it said
two things (the `%=` lines of `answers/changes.tsv`). One that shows nowhere at all is not asked, and is printed when the answers
are written.

`python client-answers/change_questions.py <changes.jsonl>` asks what is left, `… <says.jsonl> say` has every element of 24 screens
say all it can, and `… write <changes.jsonl> <says.jsonl>` writes the answers; asking everything takes ARK's code half an hour.

Four still differ. The letters of a font file are the reason for `UPrimalRichTextBlock::SetText`, `UPrimalRichTextBlock::SetString` and `UWidget::GetDesiredSize`, as above;
`UTextBlock::SetFontDrawScalar` differs for a size below nothing.

## The mouse

`client-answers/pointer_questions.py` puts a screen in a window of ARK's own `FSlateApplication`, which runs without Windows: what it
asks the system is answered by name, everything else is its own code. The mouse is held over the middle of everything the screen
has, and then moves to, presses and lets go up to eight different elements. The answers are what is under each place, what is drawn
after each step (only the lines that are not as at rest) and which element's script hears a click or a text that is done. Ours is
`umg_pointer.blood`, asked in `stock_answers_mouse.blood`; the client takes its clicks by the same rules. A click heard in a screen
within the screen is -1: the element has no number in the outer screen's file.

`python client-answers/pointer_questions.py <mouse.jsonl>` asks what is left (half an hour for all), `… write <mouse.jsonl>` writes
`answers/mouse.tsv`, of the screens ours draws the same when nothing touches them.

## Keys and the wheel

`python client-answers/pointer_questions.py keys <keys.jsonl>` asks the same application for what no mouse alone does. A box is
clicked, written in, gone about in with the arrows, Home and End, has letters taken out, and is left with Enter; over anything
else, a list first, the wheel turns both ways and is followed by a double click. After each step a tenth of a second goes by
(`SWidget::TickWidgetsRecursively`): a list goes where the wheel sent it and shows its bar, and the caret goes to its letter. `… keys
write <keys.jsonl>` writes `answers/keys.tsv`. Ours are `umg_pointer.blood` and `umg_scroll.blood`.

The letters written are ones whose width FreeType leaves as the file has it ("A", "b"). Others stand up to a pixel off, for the
reason above ("c" is one), and are not asked.

## Animations (`MovieScene`)

`client-answers/movie_scene_questions.py` records real widget-animation curve evaluations for all 36 cooked screens that hold
`MovieScene` tracks (`client-answers/answers/movie_scenes.tsv`), running `ShooterGame.exe`'s own
`UMovieSceneColorSection::Eval`, `FMovieScene2DTransformTrackInstance::Update`, and `FMovieSceneMarginTrackInstance::Update`
in Unicorn over every cooked `MovieSceneColorSection`, `MovieScene2DTransformSection`, and `MovieSceneMarginSection` across
start, interior, end, and out-of-range timestamps. `ark-client-list/parts/10-screen.tsv` requires these functions for the
`MovieScene` part of cooked screens. `MovieSceneAnswers.answer` in `moviescene_runtime.blood` (wired in `stock_answers.blood`
and `tools/answer-cache.py`) evaluates all 918 rows across all 36 screens in pure Blood with 0 diffs.
