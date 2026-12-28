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

The same answers prove the functions they hang on, without a question for each. `client-answers/reached.py` notes every function
of the client's list that runs while ARK makes and paints a screen, then has ARK paint one again with that function made to do
nothing. If something on the screen changes, the function was asked there, and its `%=` lines name every screen it runs in that
ours draws the same: it stops being proven when one of them is drawn otherwise. One without which nothing changes, or ARK's code
only stops, is not counted. Functions with the same instructions are one in the program, so none of those is either.

Eight still differ. Five have texts in a font *file*, whose letters ARK's FreeType makes a pixel wider or narrower than the
file says (`CookingUI`, `SteamInventoryPopupUI`, `SubtitlesUI`, `SponsoredModsUI`, `AdminManagement`); two have texts with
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

Five still differ. The letters of a font file are the reason for `UMultiLineEditableTextBox::SetText`,
`UPrimalRichTextBlock::SetText`, `UPrimalRichTextBlock::SetString` and `UWidget::GetDesiredSize`, as above;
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
