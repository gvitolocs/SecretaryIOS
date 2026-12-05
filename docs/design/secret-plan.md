# Save and use, both through Lucina secrets

There is one store. An agent does not keep a copy, and nothing else is consulted.

**Save.** `secret_request` asks the owner for a secret by name and sends a plan: at least two steps, what it is for, and what happens once it exists. The plan is names and words. A value, or a token shape, is refused. The owner pastes the value in the app and it is saved by the usual Lucina secrets grant. The card shows the plan and, when the agent named one, the program that will use the secret.

**Use.** `secret_run` names a secret already in Lucina secrets and a program. Lucina resolves `secret://project/env/path#NAME` with the secrets store and starts the program with the value only in one environment variable (`LUCINA_SECRET`, or `env`, such as `LUCINAMAIL_PASSWORD`). That is the same placement as `outbound::child_env`. The value is not an argument, not in the plan, and not in the text that comes back.

The program is not a shell. `PATH`, `LD_PRELOAD` and the other loader variables are refused as the destination of the value. The agent does not read the secret back with its own broker.
