// After a wrong answer, a question marked wrong loses its mark as soon as
// its answer is changed: the mark is about the answer given, and the new
// one is checked only when the quiz is answered again.
for (const question of document.querySelectorAll("form.quiz fieldset.wrong")) {
  question.addEventListener(
    "change",
    () => {
      question.classList.remove("wrong");
      question.querySelector(":scope > .error")?.remove();
    },
    { once: true },
  );
}
