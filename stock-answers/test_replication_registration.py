"""Registration can belong to a subclass while the storage belongs to its parent."""
import unittest

from replicated_values import Unanswered, registration_key


class RegisteredValues(unittest.TestCase):
    def test_casing_keeps_the_registered_spelling_and_rejects_ambiguity(self):
        chain = ["AShooterPlayerState", "APlayerState", "AActor"]
        wanted = {"APlayerState": {"PlayerId"}}
        self.assertEqual(registration_key(wanted, chain, "PlayerState", "PlayerID"), "APlayerState::PlayerId")
        wanted["APlayerState"].add("PlayerID")
        with self.assertRaises(Unanswered):
            registration_key(wanted, chain, "PlayerState", "PlayerID")

    def test_only_a_registration_on_the_tested_branch_can_match(self):
        wanted = {"AShooterCharacter": {"TribeName"}, "APrimalDinoCharacter": {"TribeName"}}
        chain = ["AShooterCharacter", "APrimalCharacter", "ACharacter", "APawn", "AActor"]
        self.assertEqual(registration_key(wanted, chain, "PrimalCharacter", "TribeName"),
                         "AShooterCharacter::TribeName")
        self.assertIsNone(registration_key(wanted, chain[1:], "PrimalCharacter", "TribeName"))
        self.assertIsNone(registration_key({"AActor": {"TribeName"}}, chain, "PrimalCharacter", "TribeName"))
        with self.assertRaises(Unanswered):
            registration_key(wanted, chain, "PrimalDinoCharacter", "TribeName")
        wanted["APrimalCharacter"] = {"TribeName"}
        with self.assertRaises(Unanswered):
            registration_key(wanted, chain, "PrimalCharacter", "TribeName")


if __name__ == "__main__":
    unittest.main()
