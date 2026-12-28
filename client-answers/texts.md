# Texts

Family `texts` asks how large every text of a screen is in its font. Family `wraps` lays every text that goes on the next
line where it does not fit in seven widths and three screen sizes, and answers with the size and where each line starts and
ends (`blood-ark-client/umg_text_flow.blood`). Where a line may break at all is part of the question: ARK reads that from a
rule file of its own (`line.brk`), and so do we (`line_rules.blood`; a test asks it for every one of those texts). The words
of Thai, Khmer, Lao, Burmese, Chinese and Japanese, which ARK finds in dictionaries, are not looked up yet.
The room a screen keeps for such a text is still that of one long line.
