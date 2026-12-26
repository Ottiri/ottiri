# Features negotiate; the session transport does not break

Devices of different versions must keep working together: a Terminal on an older or newer machine can always be seen, interacted with and updated remotely. A feature one side lacks is not offered, or answers with a message; it never hides the session. The one exception is an incompatible change of the base transport. It is reserved for cases such as a security flaw and expected to be very rare, because it cuts off every machine that was not updated first.

Requiring one release on all devices would remove much version-handling code, and was rejected for that reason.
