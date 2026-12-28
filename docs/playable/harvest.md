# Harvesting on The Island

After spending a point the same survivor can use the first loose stone on a small patch. The [headless client](../../blood-ark-server/island_evening.blood) reads the attached harvesting class, package identity, instance number and size from the local B2_Near_WIP sublevel. The small world places that instance a metre in front of the survivor on the level floor. The same placement and random seed go to the stock comparison as inputs. The level, class and actual instance must all be present.

The client announces the sublevel and names the foliage actor by its full outer chain in ServerMultiUse. ARK's hand action has no ForComponent. Its controller accepts the owner and rejects a request naming just the mesh. Blood resolves that name against the map's existing IDs. The same call can name an inventory on a known actor. In that case the actor ID must reach the inventory lookup, which checks access before opening it. A harvest needs a live node. An empty world gives no resources or experience.

The client learns the foliage actor's channel from the opening bunch. It reads the instance visibility words and hide or show calls there. Item additions, stack updates, the held weapon's use animation and experience come from the player's channels. A successful hand harvest starts the controller's use delay and the separate 0.8 second wait for another hand harvest.

The next resource from a hand pick depends on whether the previous one started a stack. ARK creates a temporary item for each yield and assigns another ID to a new stack. Both halves of each ID come from the same random stream as the resource and its quantity. Blood reserves these stacks in order against the survivor's inventory and sends each change separately. A comparison of the component alone ends before item creation.

One pickup alone leaves harvesting open. The step needs the hits, yields, inventory changes, depletion and regrowth across common resources, twice in a row. No game data or messages go on the score branch.

[The stock gathering driver](../../playable/stock_gather.py) continues on the controller, inventory and held weapon from level-up. The stock bit reader checks the visible level, the full owner name, package ID and action in the client request. The driver looks up the component and its initial visibility array in the map. It calls the controller's own ServerMultiUse and follows the new item ID through the quantity update. The comparison includes the weapon that plays the animation, the next experience update, and every word of the component's visibility array.

The first case exercises one hand action. The [step](../../playable/step_06.py) reports just the comparisons it has, so the tally stops at harvesting even when those agree. The use of the small world here does not exercise selecting a target from several plants.

A hand pick can have an effect before the plant is empty. The selected damage rule supplies its own effect class. The server names the component and instance to the picking player before sending the item updates. This is separate from the map effect for breaking a tree or rock.
