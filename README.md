# Sentry

A Pumpkin plugin that records who opens shop chests and watched chests, what they take, and who breaks
them or changes their sign. It never stops players, but it keeps hoppers from emptying the chests.

## Shops

Put a sign on the side of a chest or barrel or right above it, or a hanging sign at its side or
under it, and start its first line with `[shop]`. The last line fills in with your username, which
makes you the owner. Only the owner can change, dye or wax the sign. Anyone can break it, which is
recorded. It works on barrels, chests, trapped chests, copper chests and
double chests.

## Watched chests

`[watch]` instead of `[shop]` records the same for a chest that isn't a shop. Items taken from it can't
be marked as stolen. It doesn't lock the chest.

## Hoppers

Hoppers can put items into a chest with one of these signs but not take any out, not even the owner's.
**Hopper minecarts still can**, because the server doesn't tell plugins about those. So can copper
golems, from copper chests. A solid block under the chest keeps minecarts away.

## Alerts

`/snitch` lists your own shops and watched chests, those with the latest alerts first. Everyone can use
it (permission `sentry:view`). `/snitch all` lists everyone's, for operators of level 2 and up
(permission `sentry:all`). A chest is yours if your username is on its sign. Java players get chest
menus, Bedrock players get the same as forms.

Each chest is named after what its sign says besides `[shop]` or `[watch]` and the owner. A double
chest is one entry. If the owner or the kind of sign changes, it counts as another chest. Its name is
red if something was taken, broken or changed.

Click a chest to see its alerts. There is an alert each time a player other than the owner opens it, breaks it, breaks its
sign, or changes the text of its sign. Everything a player did there of the same sort shares one head:
only looked, put everything back, took something, broke the chest, broke the sign, or changed the sign.

A head lists what is gone (`-`) and what was put in (`+`), most first, or the latest change of the sign.
If something was taken, broken or changed the head is enchanted. The game doesn't draw the enchantment
glint on player heads, so those heads also have a durability bar and a red name.

Click a head to see the exact items with their enchantments, durability and how many were taken,
returned or added. The head at the bottom has the exact dates. On Bedrock these are buttons under the
list.

### Stolen items

In `/snitch` the owner of a shop can click an item that was taken and not put back to mark it as stolen, and
click it again to remove the mark. While it is marked the plugin looks for it on the player who took
it (inventory, armor, off hand, ender chest), every second while they are online. It swaps it for a
stand-in, a banner pattern that looks the same, does nothing and says "Stolen from ...'s shop". The
exact original is stored inside. It comes back when the owner has the stand-in in their inventory,
or when the mark is removed and someone online has it in theirs.

- Only as many as are missing are disabled. An identical item the player already had can't be told
  apart. Use, repair and a new name don't hide an item, new enchantments do.
- An item they gave away or left in a chest is only disabled once they have it on them again.
- Operators can't mark items in shops of others. Alerts from before 0.3.0 can't be marked.
- The plugin can't know whether a customer paid. It is up to the owner to be honest.

`/snitch recover` (operator level 4, permission `sentry:recover`) gives you every item in any chest
that is marked as stolen, exactly as it was when it was taken, and lists whose it was. It works while
the thief is offline or banned. Their copies are destroyed once they turn up: disabled ones when
anyone online has them, others when the thief does. A copy that was passed on before it was marked
isn't found, so there are two of it then. An item can only be recovered once.

### Details

- Items only count as the same if everything about them matches, including enchantments and damage.
- Items put back in the same visit aren't listed as gone. If everything went back, the head isn't
  enchanted. Moving items around inside the chest
  isn't recorded.
- With several players at one chest, each gets what reached their own inventory. Anything that
  can't be matched is counted under "Maybe someone else".
- The owner is never recorded at their own chest. What they take while others have it open isn't blamed on
  the others.
- Not recorded: explosions, hopper minecarts and copper golems emptying a chest, and anything taken after the sign was
  broken or lost its `[shop]` or `[watch]`.

## Files

In `plugins/data/sentry`: `alerts.jsonl` (the last 10,000 alerts) and `skins.json` (for the heads).
The plugin needs `fs.read.data` and `fs.write.data`.

## Build

    cargo build --release --target wasm32-wasip3
