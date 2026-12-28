# Harvesting on The Island

After spending a point the same survivor gathers from a bush and a loose stone within reach of each other. The [headless client](../../blood-ark-server/island_evening.blood) reads the attached harvesting class, package identity, instance number and size from the local B2_Near_WIP sublevel. The small world places the bush a metre in front of the survivor on the level floor and the stone 35 cm beyond it. Both belong to one foliage actor. The same placement and random seed go to the stock comparison as inputs. The level, class and actual instance must all be present.

The client announces the sublevel and names the foliage actor by its full outer chain in ServerMultiUse. ARK's hand action has no ForComponent. Its controller accepts the owner and rejects a request naming just the mesh. Blood resolves that name against the map's existing IDs. The same call can name an inventory on a known actor. In that case the actor ID must reach the inventory lookup, which checks access before opening it. A harvest needs a live node. An empty world gives no resources or experience.

When a resource empties, its next draw sets the return interval between the class limits, scaled by the game mode's resource respawn period. A second node harvested on the same turn draws after that interval. A nearby survivor or structure can still prevent the return. Checking the interval alone cannot prove the resource reappears for the client.

The client learns the foliage actor's channel from the opening bunch. It reads the instance visibility words and hide or show calls there. Item additions, stack updates, the held weapon's use animation and experience come from the player's channels. A successful hand harvest starts the controller's use delay and the separate 0.8 second wait for another hand harvest.

The next resource from a hand pick depends on whether the previous one started a stack. ARK creates a temporary item for each yield and assigns another ID to a new stack. Both halves of each ID come from the same random stream as the resource and its quantity. Blood reserves these stacks in order against the survivor's inventory and sends each change separately. A comparison of the component alone ends before item creation.

One pickup alone leaves harvesting open. The step needs the hits, yields, inventory changes, depletion and regrowth across common resources, twice in a row. No game data or messages go on the score branch.

[The stock gathering driver](../../playable/stock_gather.py) continues on the controller, inventory and held weapon from level-up. The stock bit reader checks the visible level, the full owner name, package ID and action in the client request. The driver looks up both components and their visibility arrays in the map. It calls the controller's own ServerMultiUse with both instances in reach, then lets the same survivor wait a second between actions. Both worlds use one stream of harvest draws across the four requests. The comparison checks the effect class, its attachment and position, every new stack ID and quantity update, the held weapon animation, experience, both visibility arrays and the hide calls as the resources run out.

The [step](../../playable/step_06.py) reports just the comparisons it has. Even when all four hand actions agree, tool strikes, the other common resources and their return remain open.

A player can hold off a bush's return. ARK checks the bounds of the survivor's StasisComponent against the plant's search box. The game mode's ResourceNoReplenishRadiusPlayers scales the search distance. With the survivor facing forward, the Island bush still waits at 100.16 metres and can return at 100.17 metres. At half the configured distance the boundary falls between 50.16 and 50.17 metres.

A hand pick can have an effect before the plant is empty. The selected damage rule supplies its own effect class. The server names the component and instance to the picking player before sending the item updates. This is separate from the map effect for breaking a tree or rock.
