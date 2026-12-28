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
