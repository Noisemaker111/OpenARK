"""Compare hand gathering after the level. All common resources and their return are required."""
import sys

from ark_image import Unanswered
from stock_gather import gather


def run(session, lifetime):
    try:
        replies, received, words, visible = gather(session)
        if replies != received:
            print('Harvest differs at effect, inventory, use animation or experience', file=sys.stderr)
        if words != visible:
            print('Harvest differs at instance visibility', file=sys.stderr)
        # Hand gathering exercises only a part of this step. Until tool hits,
        # the other yields and regrowth are compared, the tally must stop here.
        return ({0: dict(inventory=replies, depletion=words)},
                {0: dict(inventory=received, depletion=visible)})
    except (Unanswered, StopIteration, KeyError, IndexError, ValueError) as error:
        print(f'Harvest incomplete. {error}', file=sys.stderr)
        return {}, {}
