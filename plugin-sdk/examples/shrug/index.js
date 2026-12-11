// The smallest useful plugin: three /commands. Needs only `ui:commands`.
const faces = {
    shrug: '¯\\_(ツ)_/¯',
    tableflip: '(╯°□°)╯︵ ┻━┻',
    lenny: '( ͡° ͜ʖ ͡°)',
};

for (const [name, face] of Object.entries(faces)) {
    relined.commands.register({
        name,
        description: `Append ${face}`,
        run: (args) => (args ? `${args} ${face}` : face),
    });
}
