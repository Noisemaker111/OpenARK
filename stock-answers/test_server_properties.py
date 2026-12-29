"""The property generator accepts only complete, representable constructor inputs."""
import unittest

from server_properties import Constructor, Unrepresentable, defaults


class PropertyDefaults(unittest.TestCase):
    def test_nested_array_and_inherited_member_names(self):
        value = Constructor('{(Row Color={1,2},Label=sA%2cB;,Scale=(Vector X=f3f800000)),(Row Color={0,3})}')
        self.assertEqual(value.read(), ['{Color=1,Color[1]=2,Label="A,B",Scale={X=1.0}}', '{Color=0,Color[1]=3}'])

    def test_class_references_and_signed_zero(self):
        self.assertEqual(Constructor('[@class AActor;,@class UDamageType;,@;,f80000000]').read(),
                         ['["Actor","DamageType","",-0.0]'])
        with self.assertRaises(Unrepresentable):
            Constructor('@asset UTireType;').read()

    def test_unknown_members_do_not_become_empty_defaults(self):
        for text in ('(Label Name=nNone;,Data=?)', '[(Entry Ptr=@new UItem;)]', '(X Parts=[1,2])etc'):
            with self.subTest(text=text), self.assertRaises(ValueError):
                Constructor(text).read()

    def test_integer_width_and_fixed_array(self):
        self.assertEqual(len(defaults('ByteProperty', '{0,255}')), 2)
        for kind, value in (('UInt32Property', '-1'), ('ByteProperty', '256'), ('IntProperty', '2147483648')):
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                defaults(kind, value)


if __name__ == '__main__':
    unittest.main()
