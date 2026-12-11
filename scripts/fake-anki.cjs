const http = require('node:http');
const notes = [];
const fields = ['Word', 'Turkish', 'Example'];
const server = http.createServer(async (request, response) => {
  let body = '';
  for await (const chunk of request) body += chunk;
  const { action, params = {} } = JSON.parse(body);
  let error = null;
  let result;
  switch (action) {
    case 'deckNames': result = ['AutoAnki Smoke Test']; break;
    case 'findNotes': result = notes.map(note => note.id); break;
    case 'notesInfo':
      result = notes.map(note => ({ cards: [note.id], fields: Object.fromEntries(fields.map((field, order) =>
        [field, { order, value: note.fields[field] }])) }));
      break;
    case 'cardsInfo': result = notes.map(note => ({ deckName: note.deckName })); break;
    case 'modelNames': result = ['AutoAnki Vocabulary']; break;
    case 'modelFieldNames': result = fields; break;
    case 'canAddNotesWithErrorDetail': result = [{ canAdd: true, error: null }]; break;
    case 'addNote':
      result = notes.length + 1;
      notes.push({ id: result, ...params.note });
      console.log('TEST CARD', JSON.stringify(notes.at(-1)));
      break;
    default: error = 'Unexpected action';
  }
  response.setHeader('Content-Type', 'application/json');
  response.end(JSON.stringify({ error, result: result ?? null }));
});
server.listen(18765, '127.0.0.1', () => console.log('Mock AnkiConnect listening on 127.0.0.1:18765'));
